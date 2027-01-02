"""Disposable writer fixtures shared by deterministic overlaps and Linux kills."""
from contextlib import contextmanager
import os

import trailer_faults

# Interruption checks protect 'one' and the original tip.
PATH_WRITERS = {
    'difftool-writeback': 'difftool -d --no-symlinks -t mixed',
    'rerere-replay': 'rerere',
    'multi-pick': 'cherry-pick -n side~ side',
    'merge-driver': 'merge --no-commit --no-ff side',
    'external-diff': 'diff --ext-diff HEAD~ HEAD -- two',
    'sparse-mv': 'mv --sparse sub/dir outside',
    'apply-create': 'apply -',
    'apply-delete': 'apply -',
    'apply-link': 'apply -',
    'apply-rename': 'apply -',
    'apply-work': 'apply -',
    'apply-ancestor': 'apply --build-fake-ancestor out/ancestor -',
    'clean-dir': 'clean -fd -- junk',
    'stage': 'stage -- two', 'add-path': 'add -- two', 'rm': 'rm -- two', 'mv': 'mv two moved',
    'clean': 'clean -f -- junk', 'checkout-index': 'checkout-index -f -- two',
    'restore': 'restore -- two', 'checkout': 'checkout -- two', 'read-tree': 'read-tree HEAD',
    'reset': 'reset -- two', 'apply': 'apply --cached -', 'write-tree': 'write-tree',
}

REF_WRITERS = {
    'branch': 'branch topic', 'tag': 'tag release', 'update-ref': 'update-ref refs/heads/topic HEAD',
    'symbolic-ref': 'symbolic-ref refs/heads/current refs/heads/main', 'pack-branches': 'pack-refs --all',
    'reflog': 'reflog expire --expire=all refs/heads/main', 'remote': 'remote add origin ../source',
    'replace': 'replace :two :one', 'switch': 'switch -c topic',
}

OBJECT_WRITERS = {
    'hash-object': 'hash-object -w --stdin', 'commit-tree': 'commit-tree HEAD^{tree} -p HEAD -m trial',
    'mktree': 'mktree', 'mktag': 'mktag', 'pack-objects': 'pack-objects .git/objects/pack/pack',
    'index-pack': 'index-pack --stdin', 'update-server-info': 'update-server-info',
}

OUTPUT_WRITERS = {
    'log-output': 'log --output=out/history -L1,1:two',
    'shortlog-output': 'shortlog -ns --output=out/summary HEAD',
    'diff-output': 'diff --output=out/patch HEAD~ HEAD -- two',
    'archive': 'archive --format=tar -o out/head.tar HEAD', 'bundle': 'bundle create out/head.bundle main',
    'format-patch': 'format-patch -1 --no-signature -o out', 'fast-export': 'fast-export --export-marks=out/marks HEAD',
    'mailinfo': 'mailinfo out/message out/patch', 'mailsplit': 'mailsplit -oout',
    'bugreport': 'bugreport --no-diagnose -o out -s fixture', 'diagnose': 'diagnose --mode=stats -o out -s fixture',
    'merge-file': 'merge-file out/local out/base out/remote', 'unpack-file': 'unpack-file HEAD:one',
    'init': 'init -q -b child out/child', 'init-db': 'init-db -q -b child out/child',
    'difftool': 'difftool --no-prompt --tool=mixed HEAD~ HEAD -- two',
}

MERGE_WRITERS = {
    'merge-pending': 'merge --no-commit --no-ff side', 'cherry-pick': 'cherry-pick -n side',
    'revert': 'revert -n HEAD', 'stash-save': 'stash push -m saved',
    'merge-tree': 'merge-tree --write-tree HEAD side', 'merge-recursive': 'merge-recursive base -- HEAD side',
    'merge-recursive-ours': 'merge-recursive-ours --ours base -- HEAD side',
    'merge-recursive-theirs': 'merge-recursive-theirs --theirs base -- HEAD side',
    'merge-subtree': 'merge-subtree base -- HEAD side', 'merge-resolve': 'merge-resolve base -- HEAD side',
    'merge-octopus': 'merge-octopus base -- HEAD side another',
    'merge-index': 'merge-index -o git-merge-one-file -a',
    'merge-one-file': "merge-one-file '' '' {theirs} three '' '' 100644",
    'mergetool': 'mergetool --tool=mixed --no-prompt -- two',
}

UPKEEP_WRITERS = {
    'gc-full': 'gc --quiet', 'repack-all': 'repack -ad', 'prune-loose': 'prune --expire=now',
    'prune-duplicate': 'prune-packed', 'refresh-status': 'status --porcelain=v2',
    'unpack-objects': 'unpack-objects -q', 'refresh-diff': 'diff -- two',
    'fsck': 'fsck --lost-found', 'fsck-objects': 'fsck-objects --lost-found',
}

HISTORY_WRITERS = {
    'commit-staged': 'commit -qm three', 'history': 'history fixup --update-refs=head HEAD',
    'quiltimport': 'quiltimport', 'rebase-ff': 'rebase topic',
    'filter-branch': 'filter-branch --prune-empty -- topic',
    'replay': 'replay --onto main --ref=refs/heads/result base..topic',
}

TRANSFER_WRITERS = {
    'push': 'push origin main:published', 'send-pack': 'send-pack ../source main:refs/heads/published',
    'pull': 'pull --ff-only origin main', 'fetch-pack': 'fetch-pack --no-progress ../source refs/heads/main',
    'backfill': 'backfill --all',
}

# These commands need arguments constructed from the fixture. The others
# name their driver directly in the invocation tables above.
DRIVER = {
    'clone-local': 'clone', 'module-add': 'submodule', 'module-absorb': 'submodule',
    'module-deinit': 'submodule', 'module-update': 'submodule', 'module-fetch': 'fetch',
    'module-helper': 'submodule--helper', 'linked-move': 'worktree', 'linked-remove': 'worktree',
    'linked-repair': 'worktree', 'sparse-set': 'sparse-checkout', 'config-edit': 'config',
    'config-rename': 'config', 'config-remove': 'config', 'bisect-start': 'bisect', 'am-apply': 'am',
    'notes-merge': 'notes', 'refs-migrate': 'refs', 'maintenance-pack': 'maintenance',
    'graph-expire': 'commit-graph', 'expire-midx': 'multi-pack-index', 'split-index': 'update-index',
    'store': 'credential-store', 'rerere-record': 'rerere', 'import-checkpoint': 'fast-import',
    'clone-claimed': 'clone',
    'module-rm': 'rm',
    'remote-https': 'remote-https',
    'http-fetch': 'http-fetch',
    'linked-add': 'worktree',
}
for table in (PATH_WRITERS, REF_WRITERS, OBJECT_WRITERS, OUTPUT_WRITERS, MERGE_WRITERS,
              UPKEEP_WRITERS, HISTORY_WRITERS, TRANSFER_WRITERS, {'remote-http': 'remote-http'}):
    if DRIVER.keys() & table.keys():
        raise ValueError(('duplicate writer', DRIVER.keys() & table.keys()))
    DRIVER.update((case, args.split()[0]) for case, args in table.items())
WRITERS = tuple(DRIVER)

# Additional error replays. Unlike the paired overlaps these use no peer gate.
# Recovery messages and saved-work guarantees are native invariants.
NATIVE_RECOVERY = {
    'checkout-merge': 'checkout --merge topic',
    'merge-autostash': 'merge --autostash topic',
    'stash-untracked': 'stash push -u -m saved',
    'pop-untracked': 'stash pop',
    'push-quiet': 'stash push -q -u -m saved',
    'pop-quiet': 'stash pop -q',
    'pull-auto': 'pull --no-rebase --autostash origin main',
    'rebase-auto': 'rebase --autostash topic',
}
STASH_PUSH = ('stash-untracked', 'push-quiet')
STASH_POP = ('pop-untracked', 'pop-quiet')
LOCAL_WRITERS = {
    **NATIVE_RECOVERY,
    'reset-keep': 'reset --keep topic',
    'reset-merge': 'reset --merge topic',
    'sparse-dirty': 'sparse-checkout set --cone inside',
    'smudge': 'checkout topic',
}

IO_COMMANDS = {
    'archive-remote': 'archive --remote=. --format=tar -o out/head.tar HEAD',
    **LOCAL_WRITERS,
    'mv-batch': 'mv -f two three out',
    'module-move': 'mv sub out',
    'module-move-dir': 'mv group out',
    'module-rm-populated': 'rm sub',
    'module-rm-embedded': 'rm sub',
    'fetch-shallow': 'fetch --depth=1 origin',
    'repack-cruft': 'repack --cruft -dn',
    'repack-rollup': '-c repack.midxNewLayerThreshold=2 repack -dn --geometric=2 --write-midx=incremental',
    'index-thin': 'index-pack --stdin --fix-thin',
    'index-keep': 'index-pack --stdin --keep=fixture',
    'merge-content': 'merge-one-file',
    'merge-images': 'merge-one-file',
    'commit-amend': 'commit --amend -qm amended',
    'stash-pop': 'stash pop',
    'stash-drop': 'stash drop',
    'reset-hard': 'reset --hard HEAD',
    'packed-refs': 'update-ref -d refs/heads/packed',
    'fetch': 'fetch origin',
    'config-set': 'config trial.value saved',
    'repack-bitmap': 'repack -ad --write-bitmap-index',
    'checkout-topic': 'checkout topic',
    'checkout-detach': 'checkout --detach topic',
    'merge-file-linked': OUTPUT_WRITERS['merge-file'],
    trailer_faults.WRITER: trailer_faults.COMMAND,
}
IO_WRITERS = WRITERS + tuple(IO_COMMANDS)

# Include unlink sites for destructive operations, including sparse eviction.
UNLINK_ONLY = {'module-rm-populated', 'module-rm-embedded', 'apply-delete', 'sparse-mv', 'clean', 'clean-dir', 'prune-loose', 'prune-duplicate', 'linked-remove', 'expire-midx'}

# Only the client's own file effects are in scope, not output to a pipe,
# cache-daemon IPC or arbitrary commands invoked by hooks and helpers.
# The default interpret-trailers writes stdout; its in-place mode is in IO_COMMANDS.
NO_FILE_EFFECT = set('''
annotate blame cat-file check-attr check-ignore check-mailmap check-ref-format cherry column count-objects
credential credential-cache credential-cache--daemon describe diff-files diff-index diff-pairs diff-tree
difftool--helper fmt-merge-msg for-each-ref for-each-repo format-rev get-tar-commit-id grep help hook
interpret-trailers last-modified ls-files ls-remote ls-tree merge-base merge-ours name-rev pack-redundant
patch-id pickaxe range-diff remote-ext repo request-pull rev-list rev-parse sh-i18n--envsubst show
show-branch show-index show-ref stripspace url-parse var verify-commit verify-pack verify-tag version
web--browse whatchanged
'''.split())


def coverage(commands):
    covered = set(DRIVER.values())
    unknown = commands - covered - NO_FILE_EFFECT
    stale = (covered | NO_FILE_EFFECT) - commands
    if unknown or stale or covered & NO_FILE_EFFECT:
        raise ValueError(('writer classification', 'unclassified', sorted(unknown), 'stale', sorted(stale),
                          'both', sorted(covered & NO_FILE_EFFECT)))
    print(len(covered), 'writer commands in', len(WRITERS), 'overlap and interruption fixtures')


@contextmanager
def fixture(r, name):
    if name not in ('remote-http', 'remote-https', 'http-fetch'):
        yield prepare(r, name)
        return
    if name == 'http-fetch':
        r.env['TMPDIR'] = str(r.base)
        r.bundle = pack_input(r, r.git('rev-list --objects --all') + b'\n')
        r.pack_id = r.bundle[-(len(r.b) // 2):].hex()
    with http_request(r, name) as request:
        yield request


@contextmanager
def http_request(r, name):
    from scenarios.smart_http import backend, RESOURCE
    from urllib.parse import urlsplit
    with backend(r) as base:
        if name == 'http-fetch':
            yield [name, '--packfile=' + r.pack_id, '--index-pack-arg=index-pack',
                   '--index-pack-arg=--stdin', base + '/seed.bundle'], b''
        else:
            url = 'http://' + urlsplit(base).netloc + '/resource'
            r.expected_resource = RESOURCE
            yield [name, url], f'get {url} received\n\n'.encode()


def references(r):
    rows = r.git('for-each-ref --format=%(refname)%09%(objectname)').splitlines()
    refs = dict(line.split(b'\t') for line in rows)
    if b'refs/heads/keep-tip' not in refs:
        raise RuntimeError('empty or incomplete reference receipt')
    return refs


def acknowledged(r):
    # Preserve objects that existed before this command, even if it moves a
    # branch or replaces an index entry. A promisor fixture starts with a hole.
    objects = r.git('--no-replace-objects rev-list --objects --no-object-names --missing=print --all')
    ids = {oid for oid in objects.splitlines() if not oid.startswith(b'?')}
    for entry in r.git('ls-files -s -z').split(b'\0'):
        if entry and not entry.startswith(b'160000 '):
            ids.add(entry.split()[1])
    return sorted(ids), references(r)


def check_acknowledged(r, receipts, writer):
    ids, refs = receipts
    current = references(r)
    # HEAD is checked against the fixture's expected old and new tips separately.
    moving = {b'refs/heads/main'}
    if writer == 'filter-branch':
        moving.add(b'refs/heads/topic')
    if writer == 'notes-merge':
        moving.add(b'refs/notes/commits')
    if writer in ('stash-pop', 'stash-drop'):
        top = current.get(b'refs/stash')
        if top == r.older:
            if r.git('rev-parse stash@{0}') != r.older or r.git('reflog show --format=%H stash') != r.older:
                raise RuntimeError('surviving stash not reachable by name')
            survivor = r.run('show stash@{0}:two')
            if survivor.returncode or survivor.stdout != b'older\n':
                raise RuntimeError('surviving stash lost its content')
            if writer == 'stash-pop' and (r.root/'two').read_bytes() != b'saved\n':
                raise RuntimeError('dropped stash before restoring work')
            moving.add(b'refs/stash')
        elif r.git('reflog show --format=%H stash').splitlines() != [refs[b'refs/stash'], r.older]:
            raise RuntimeError('stash reference and reflog disagree after deletion')
    for name, oid in refs.items():
        if writer in STASH_POP and name == b'refs/stash' and name not in current:
            check_publication(r, writer)
            continue
        if writer == 'packed-refs' and name == b'refs/heads/packed' and name not in current:
            continue
        if name not in current or (name not in moving and current[name] != oid):
            raise RuntimeError(('lost acknowledged reference', name, oid, current.get(name)))
    actual = r.git('--no-replace-objects cat-file --batch-check=%(objectname)', b'\n'.join(ids) + b'\n')
    if actual.splitlines() != ids:
        raise RuntimeError(('lost acknowledged objects', sorted(set(ids) - set(actual.splitlines()))))
    if writer in ('merge-file', 'merge-file-linked'):
        local = r.root/'out/local'
        if local.read_bytes() not in (b'old\n', b'new\n'):
            raise RuntimeError('truncated merge input')
        if writer == 'merge-file-linked' and not local.samefile(r.root/'out/alias'):
            raise RuntimeError('broke merge input hard link')
    if writer == 'stash-save':
        path = r.root/'two'
        if not path.is_symlink() and path.is_file() and path.read_bytes() == b'saved\n' and not hasattr(r, 'saved_tip'):
            return
        # A failed checkout can leave two missing and the next push can record that deletion.
        stack = r.git('reflog show --format=%H stash').decode().splitlines()
        saved = getattr(r, 'saved_tip', stack[-1] if stack else None)
        if saved not in stack or r.oid(saved + ':two') != r.saved or r.git('show ' + saved + ':two') != b'saved':
            raise RuntimeError('lost stashed work')
        r.saved_tip = saved


def retry_state(r, algorithm, base=None):
    from state import snapshot
    import re
    import overlap
    base = base or r.base
    image = snapshot(overlap.GIT, base, r.env, algorithm)
    for name in ('io.log', 'injected'):
        image.pop(name, None)
    for name, entry in list(image.items()):
        if isinstance(entry, tuple) and isinstance(entry[1], bytes):
            image[name] = entry[0], entry[1].replace(os.fsencode(base), b'<ROOT>')
        if re.fullmatch(r'repo/\.merge_file_[a-z0-9]{6}', name):
            image.setdefault('inspection files', []).append(image.pop(name))
    if 'inspection files' in image:
        image['inspection files'].sort()
    return image


def rerere_retry(r, result, baseline, algorithm):
    import shutil
    import tempfile
    from pathlib import Path
    # rerere.c:assign_variant chooses the first unused slot. An installed
    # preimage without a published MERGE_RR is occupied, not disposable.
    record = 'repo/.git/MERGE_RR'
    before = baseline.copy()
    mode, row = before.pop(record)
    key, name = row.split(b'\t')
    image = 'repo/.git/rr-cache/' + key.decode() + '/preimage'
    if (result.returncode != 128 or name != b'one\0' or image + '.1' in before
            or before[image][1] != b'<<<<<<<\nmain\n=======\nside\n>>>>>>>\n'
            or retry_state(r, algorithm) != before):
        raise RuntimeError('failed rerere publication changed more than the record')
    change = {record: (mode, key + b'.1\tone\0'), image + '.1': before[image]}
    with tempfile.TemporaryDirectory() as td:
        base = Path(td).resolve()
        peer = shutil.copytree(r.root, base/'repo', symlinks=True)
        # Copied worktree stat data can differ. Require exactly the same two changes there too.
        initial = retry_state(r, algorithm, base)
        r.git('rerere', cwd=peer)
        if retry_state(r, algorithm, base) != initial | change:
            raise RuntimeError('Git did not record the expected second preimage')
        r.git('fsck --full --strict', cwd=peer)
    return before | change


def check_merge_backup(r, retry):
    backup, = r.root.glob('two_BACKUP_*')
    warning = b'Backup already exists; recovery copy retained at '
    if (not backup.name.removeprefix('two_BACKUP_').isdigit() or backup.is_symlink()
            or backup.read_bytes() != r.merge_input or (r.root/'two.orig').read_bytes() != b'two\n'
            or not any(line.startswith(warning) and os.path.normpath(line[len(warning):]) == os.fsencode(backup)
                       for line in retry.stderr.splitlines())):
        raise RuntimeError('missing merge backup, retry input or recovery warning')
    r.merge_backup = {str(backup.relative_to(r.base)): (backup.stat().st_mode, r.merge_input)}


DRIVER_CHECK = 'test "$(cat %O)" = two && test "$(cat %A)" = main && test "$(cat %B)" = side && '


def check_driver_failure(r, result, tip, full, events):
    if full:
        # The failed strategy records ORIG_HEAD before reporting the driver error.
        path = '.git/reftable/tmp' if r.git('rev-parse --show-ref-format') == b'reftable' else '.git/ORIG_HEAD.lock'
        if (len(events) < 2 or events[-2][2] != 'driver-output' or events[-1][2] != path
                or result.returncode != 128 or b'fatal: ' not in result.stderr or b'os error 28' not in result.stderr
                or r.run('rev-parse --verify -q ORIG_HEAD').returncode != 1):
            raise RuntimeError(('expected failed ORIG_HEAD after driver ENOSPC', events, result.stderr[:200]))
    elif (result.returncode != 2 or b'failed to execute internal merge' not in result.stderr
          or r.oid('ORIG_HEAD') != tip):
        raise RuntimeError(('expected failed merge strategy', result.returncode, result.stderr[:200]))
    if (r.oid() != tip or r.oid(':two') != r.oid('HEAD:two') or r.git('ls-files -u')
            or (r.root/'two').read_bytes() != b'main\n' or any(os.path.lexists(r.dot/name) for name in MERGE_STATE)):
        raise RuntimeError(('published a failed driver result or wrong failure', result.returncode, result.stderr[:200]))


def check_am_index(r, result, key, baseline, algorithm, original, tip, mail):
    op, _, phase = key
    if phase not in (1, 2):
        return  # Preliminary refresh or a discarded guard.
    if r.git('rev-parse --show-ref-format') == b'reftable':
        check_listed_tables(r)
    if r.git('symbolic-ref HEAD') != b'refs/heads/main' or r.oid('ORIG_HEAD') != tip:
        raise RuntimeError('am changed branch or lost original tip')
    if (r.root/'two').read_bytes() != b'two\n':
        raise RuntimeError('missing installed patch')
    if not result.returncode:
        if phase != 2 or r.oid() != r.b or r.oid('HEAD^') != tip:
            raise RuntimeError('unexpected am publication')
        # write_index_as_tree may leave exactly the invalidated root from the staged image.
        name = 'repo/.git/index'
        mode, index = baseline[name]
        tree, = [k for k in index if isinstance(k, tuple) and k[-1] == b'TREE']
        oid = r.oid('HEAD^{tree}')
        if not index['checksum'] or index[tree] != (((b'', 2, 0, oid),), b'\0' + b'2 0\n' + bytes.fromhex(oid)):
            raise RuntimeError('bad clean am cache tree')
        invalid = (((b'', -1, 0, ''),), b'\0-1 0\n')
        expected = baseline | {name: (mode, index | {tree: invalid})}
        if retry_state(r, algorithm) != expected:
            raise RuntimeError('am refresh failure changed more than the invalidated root')
    else:
        journal = r.dot/'rebase-apply'
        if (result.returncode != 128 or r.oid() != tip or (journal/'next').read_bytes() != b'1\n'
                or (journal/'last').read_bytes() != b'1\n' or (journal/'0001').read_bytes() != mail
                or (journal/'abort-safety').read_bytes() != tip.encode() + b'\n'
                or (journal/'final-commit').read_bytes() != b'two\n' or not (journal/'patch').read_bytes()):
            raise RuntimeError('lost interrupted am journal or moved HEAD')
        if phase == 1 and (r.dot/'index').read_bytes() != original:
            raise RuntimeError('failed am staging replaced the original index')
        if phase == 2 and r.git('ls-files -s -- two') != b'100644 ' + r.git('rev-parse ' + r.b + ':two') + b' 0\ttwo':
            raise RuntimeError('failed cache-tree update lost staged patch')
    print('verified am index', op, phase, result.returncode, flush=True)


def driver_install_site(writer, op, path):
    if writer != 'merge-driver':
        return False
    if op in ('write', 'close') and path in ('two', '.git/index.lock', '.git/AUTO_MERGE.lock'):
        return True
    if op == 'rename' and path in ('0', '.git/index', '.git/AUTO_MERGE'):
        return True
    return op in ('write', 'close', 'link', 'rename') and path.startswith('.git/reftable/')


def check_driver_install(r, tip, result, site, diagnostics):
    if site[0] == 'rename' and site[2] == '0' and result.returncode != 128:
        raise RuntimeError(('failed to stop before retiring merge input', site, result.returncode))
    # This fixture starts clean. A retry can hide a missing tracked file by
    # saving its deletion as a new stash before installing the merge again.
    if not result.returncode:
        if site[2] == 'two':
            raise RuntimeError('ignored failed merge worktree output')
        return
    if (r.oid() != tip or r.oid('main') != tip or r.oid(':two') != r.oid('HEAD:two') or r.git('ls-files -u')
            or any(os.path.lexists(r.dot/name) for name in MERGE_STATE)):
        raise RuntimeError(('unexpected index or journal after failed merge installation', site))
    if site[2].startswith('.git/reftable/'):
        check_listed_tables(r)
    work = r.root/'two'
    if work.is_symlink() or not work.is_file() or work.read_bytes() != b'main\n':
        problem = ('lost clean merge preimage', site, 'missing' if not os.path.lexists(work) else 'changed')
        if diagnostics is None:
            raise RuntimeError(problem)
        # Still exercise the original command retry and compare the full image.
        print('failed first-state check', problem, flush=True)
        diagnostics.append(problem)


CHECKOUT_HEAD = ('checkout-topic', 'checkout-detach', 'smudge')


def check_checkout_commit(r, writer, result, old, new):
    prefix = b'warning: HEAD was updated to '
    lines = result.stderr.splitlines()
    warnings = [line for line in lines if line.startswith(prefix)]
    if r.oid('main') != old or r.oid('topic') != new:
        raise RuntimeError('checkout moved a branch tip')
    history = r.git('reflog --format=%H%x20%gs HEAD')
    if r.oid() == old:
        if warnings or history != r.checkout_log or r.git('symbolic-ref HEAD') != b'refs/heads/main':
            raise RuntimeError('incorrect checkout report or history before publication')
        return False
    target = new.encode() if writer == 'checkout-detach' else b'refs/heads/topic'
    entry = new.encode() + b' checkout: moving from main to topic\n'
    if (result.returncode != 128 or not any(line.startswith(b'fatal: ') for line in lines)
            or warnings != [prefix + target + b'; do not retry'] or history != entry + r.checkout_log
            or r.oid() != new or r.oid('HEAD@{1}') != old):
        raise RuntimeError(('unverified late checkout failure', result.returncode, result.stderr[:300]))
    check_publication(r, writer)
    return True


def check_head_commit(r, writer, result, old, new):
    warning = b'warning: HEAD was updated to '
    if r.oid() == old:
        if warning in result.stderr:
            raise RuntimeError(('reported an update that did not commit', writer))
        return False
    expected = warning + f'{new} (previously {old}); do not retry'.encode()
    lines = result.stderr.splitlines()
    # Reset reports a HEAD transaction error as 1. A failed pull or later cleanup is fatal.
    statuses = {128: b'fatal: '} if writer == 'pull' else {1: b'error: ', 128: b'fatal: '}
    error = statuses.get(result.returncode)
    if (not error or not any(line.startswith(error) for line in lines)
            or [line for line in lines if line.startswith(warning)] != [expected]
            or r.oid('main') != new or r.oid('ORIG_HEAD') != old
            or r.oid('HEAD@{1}') != old or r.oid('main@{1}') != old or r.git('symbolic-ref HEAD') != b'refs/heads/main'):
        raise RuntimeError(('unverified late HEAD failure', writer, result.returncode, result.stderr[:300]))
    if writer == 'pull':
        action = b'pull --ff-only origin main: '
        if (r.oid('origin/main') != new or r.oid('FETCH_HEAD') != new
                or r.git('reflog --format=%H%x20%gs origin/main') != new.encode() + b' ' + action + b'storing head'
                or (r.dot/'FETCH_HEAD').read_bytes() != new.encode() + b"\t\tbranch 'main' of ../source\n"):
            raise RuntimeError('missing fast-forward fetch receipts')
    check_publication(r, writer)
    return True


TRACKING_FETCH = ('fetch', 'module-fetch', 'fetch-shallow')
MERGE_STATE = ('MERGE_HEAD', 'MERGE_MODE', 'MERGE_MSG')
TOOL_OUTPUT = '../.fori-stage-#/right/two'


MAIN = 'refs/heads/main'
TRACKING = 'refs/remotes/origin/published'


def coupled_log(writer, op, path):
    if writer == 'push':
        branch = TRACKING
    elif writer in ('commit-staged', 'commit-amend', 'history', 'pull', 'reset-keep', 'reset-merge'):
        branch = MAIN
    else:
        return None
    if op == 'rename' and path == '.git/' + branch:
        return branch
    if op in ('write', 'close') and (path == '.git/logs/' + branch or (branch == MAIN and path == '.git/logs/HEAD')):
        return branch
    return None


def publication_files(r, branch):
    # Check the raw bytes: the visible history can hide a partial final line.
    files = {}
    for name in {'HEAD', MAIN, branch, 'logs/HEAD', 'logs/' + MAIN, 'logs/' + branch}:
        path = r.dot/name
        try:
            info = path.lstat()
        except FileNotFoundError:
            continue
        if path.is_symlink() or not path.is_file():
            raise RuntimeError(('redirected publication file', name))
        files[name] = info.st_mode, path.read_bytes()
    return files


def unpublished(r, writer, result, branch, previous, tip, clean):
    expected = 1 if writer in ('reset-merge', 'reset-keep') else 128
    if (result.returncode != expected or b'warning: HEAD was updated to ' in result.stderr
            or r.oid() != tip or r.oid('main') != tip or r.git('symbolic-ref HEAD') != MAIN.encode()):
        raise RuntimeError(('incorrect unpublished reference result', writer, result.returncode, result.stderr[:160]))
    current = publication_files(r, branch)
    if current != previous:
        changed = sorted(k for k in current.keys() | previous.keys() if current.get(k) != previous.get(k))
        raise RuntimeError(('unpublished update changed reference or log', writer, changed))
    if branch == TRACKING:
        if branch.encode() in references(r):
            raise RuntimeError('failed tracking update became visible')
        check_peer(r, writer, tip, False)
        for name in ('refs/heads/published', 'logs/refs/heads/published'):
            path = r.base/'source/.git'/name
            if (path.is_symlink() or not path.is_file()
                    or (path.stat().st_mode, path.read_bytes()) != clean['source/.git/' + name]):
                raise RuntimeError(('changed receiving publication', name))
    print('verified unpublished reference and raw logs', writer, branch, flush=True)


def check_first_failure(r, writer, result, site=None):
    if (writer in TRACKING_FETCH and site and site[0] == 'write'
            and site[2] in ('.git/reftable/tmp', '.git/reftable/tables.list.lock')
            and r.git('for-each-ref --format=%(refname) refs/remotes/') == b'refs/remotes/origin/main'):
        incoming = r.fetched.decode() if writer == 'module-fetch' else r.incoming
        if writer == 'fetch-shallow':
            check_publication(r, writer)
        if result.returncode != 128 or r.oid('FETCH_HEAD') != incoming or r.oid('origin/main') != incoming:
            raise RuntimeError('incomplete tracking update before compaction')
        r.tracking_published = True
    elif writer == 'mergetool' and (r.root/'two.orig').exists():
        r.merge_input = (r.root/'two').read_bytes()
        if r.merge_input != b'remote\n' or (r.root/'two.orig').read_bytes() != b'two\n':
            raise RuntimeError('damaged merge input or original backup')
    elif writer == 'difftool-writeback':
        completed = (r.base/'edited').is_dir()
        child = site and site[2] == TOOL_OUTPUT and site[0] in ('write', 'close')
        right = b'tool edit\n'
        if child:
            if completed or result.returncode != {'write': 2, 'close': 3}[site[0]]:
                raise RuntimeError('diff tool failure was not propagated')
            if site[0] == 'write':
                right = b''
        # The failed child can leave a truncated draft, never a truncated worktree file.
        stages = list(r.base.glob('.fori-stage-*'))
        if child or (completed and stages):
            stage, = stages
            if (os.fsencode(stage/'right') not in result.stderr or (r.root/'two').read_bytes() != b'local edit\n'):
                raise RuntimeError('missing write-back recovery location or original input')
            r.retained_edit = {}
            for directory in (stage, stage/'left', stage/'right'):
                if directory.is_symlink() or not directory.is_dir():
                    raise RuntimeError('invalid write-back directory')
                r.retained_edit[str(directory.relative_to(r.base))] = directory.stat().st_mode
            for side, data in [('left', b'two\n'), ('right', right)]:
                path = stage/side/'two'
                if path.is_symlink() or not path.is_file() or path.read_bytes() != data:
                    raise RuntimeError('damaged write-back image')
                r.retained_edit[str(path.relative_to(r.base))] = path.stat().st_mode, data
    elif writer == 'reset-hard' and r.git('reflog -1 --format=%gs HEAD') == b'reset: moving to HEAD':
        check_publication(r, writer)
        if not r.oid('ORIG_HEAD') == r.oid('HEAD') == r.oid('keep-tip'):
            raise RuntimeError('wrong committed hard reset tips')
    elif writer in STASH_PUSH + STASH_POP + ('stash-save', 'stash-pop'):
        tip = r.run('rev-parse --verify refs/stash')
        if not tip.returncode and tip.stdout.strip() in result.stderr and b'stash@{0}' in result.stderr:
            if r.git('rev-parse stash@{0}') != tip.stdout.strip() or r.run('show stash@{0}:two').stdout != b'saved\n':
                raise RuntimeError('named stash lost tracked content')
            if writer in STASH_PUSH + STASH_POP and r.run('show stash@{0}^3:extra').stdout != b'untracked edit\n':
                raise RuntimeError('named stash lost untracked content')
            r.first_stash = tip.stdout.strip()
    elif writer == 'module-add' and (r.root/'.gitmodules').exists():
        if (r.git('config -f .gitmodules submodule.sub.path') != b'sub'
                or r.git('config -f .gitmodules submodule.sub.url') != b'../source'
                or r.git('config submodule.sub.active') != b'true'
                or r.git('config submodule.sub.url') != bytes((r.root/'../source').resolve())
                or r.git('-C sub rev-parse HEAD') != r.git('-C ../source rev-parse HEAD')
                or r.git('-C sub status --porcelain') or (r.root/'sub/two').read_bytes() != b'two\n'):
            raise RuntimeError('incomplete named submodule')


# Only after verifying the first failure's named content, never by exit status alone.
ACCEPTED_RETRY = {
    'stash-again': 'A second push can add an entry above the complete original stash.',
    'stash-reset': 'A clean retry need not repeat the interrupted reset metadata update.',
    'pop-staged': 'The restored file can remain staged if the first unstage failed.',
    'pop-compaction': 'The pop committed, but its final two tables have not been combined.',
    'fetch-compaction': 'Retry combined the published tracking table with the new origin/HEAD update.',
    'tool-images': 'The failed write-back retained the named input and verified draft for recovery.',
    'merge-backup': 'The retry retained its named input rather than overwriting the original backup.',
    'reset-log': 'Retry can repeat the HEAD line written before the branch log failed.',
    'rebase-detached': 'With the same pending journal both clients require explicit continuation of the original branch.',
}


def logical_refs(image):
    # Compare logical records across different compaction boundaries, including unrelated logs.
    view = image.copy()
    root = 'repo/.git/reftable/'
    if root + 'tables.list' in view:
        mode, stack = view.pop(root + 'tables.list')
        view['stack mode'] = mode
        for name in stack.decode().splitlines():
            permissions, table = view.pop(root + name)
            for key in sorted(k for k in table if isinstance(k, tuple)):
                kind, ref = key[:2]
                path = 'repo/.git/' + ('logs/' if kind == 'log' else '') + ref.decode()
                if kind == 'ref' and ref not in (b'refs/stash', b'ORIG_HEAD'):
                    path = 'table:' + path
                if kind == 'log':
                    view.setdefault(path, (permissions, []))[1].append(table[key])
                else:
                    view[path] = permissions, table[key][1:]
    else:
        for name in ('HEAD', 'refs/stash'):
            path = 'repo/.git/logs/' + name
            mode, lines = view[path]
            view[path] = mode, lines.splitlines(keepends=True)
    return view


def stash_difference(r, expected, actual, path):
    old, new = logical_refs(expected), logical_refs(actual)
    saved = old['references'][b'refs/stash'][1]
    if r.first_stash != saved or saved not in r.git('reflog show --format=%H stash').splitlines():
        return None
    # The reset of a push can also fail in its index, after the file was written:
    # the change is then still staged and the next push saves it again.
    pushed_again = not hasattr(r, 'saved_tip') and len(r.git('reflog show --format=%H stash').splitlines()) == 2
    if path == 'two' or (path == '.git/index.lock' and (pushed_again or getattr(r, 'saved_tip', '').encode() == saved
                         and r.oid('stash^1') == r.b and r.oid('stash^2^{tree}') == r.oid('HEAD^{tree}')
                         and r.git('diff --name-status HEAD stash') == b'D\ttwo')):
        if (r.git('reflog show --format=%H stash').splitlines() != [r.git('rev-parse stash'), saved]
                or new['repo/.git/refs/stash'][0] != old['repo/.git/refs/stash'][0]):
            return None
        refs = new['references'].copy()
        refs[b'refs/stash'] = old['references'][b'refs/stash']
        new['references'] = refs
        new['repo/.git/refs/stash'] = old['repo/.git/refs/stash']
        log = 'repo/.git/logs/refs/stash'
        mode, entries = new[log]
        new[log] = mode, entries[:-1]
        extra = set(r.git('rev-list --objects --no-object-names stash ^stash@{1}').splitlines())
        extra.difference_update(old['objects'])
        new['objects'] = {k: v for k, v in new['objects'].items() if k not in extra}
        return 'stash-again' if new == old else None
    if path in ('.git/index.lock', '.git/ORIG_HEAD.lock', '.git/logs/HEAD', '.git/reftable/tmp', '.git/reftable/tables.list.lock'):
        if b'ORIG_HEAD' not in new['references']:
            old['references'] = old['references'].copy()
            old['references'].pop(b'ORIG_HEAD')
            old.pop('repo/.git/ORIG_HEAD')
        log = 'repo/.git/logs/HEAD'
        if old[log] != new[log]:
            mode, entries = old[log]
            old[log] = mode, entries[:-1]
        return 'stash-reset' if new == old else None


def uncompacted_pop(expected, actual):
    # The two final updates are disjoint. Require every record (including log
    # tombstones) and absolute update number, not just the visible stash tip.
    root = 'repo/.git/reftable/'
    stack = root + 'tables.list'
    if stack not in expected or stack not in actual:
        return False
    split = expected.copy()
    mode, names = split[stack]
    entries = names.decode().splitlines(keepends=True)
    if not entries or not entries[-1].endswith('\n'):
        return False
    permissions, combined = split.pop(root + entries.pop()[:-1])
    first, last = combined['range']
    if last != first + 1:
        return False
    auto = ('ref', b'AUTO_MERGE')
    stash = ('ref', b'refs/stash')
    if auto not in combined or stash not in combined or combined[auto][0] != 0 or combined[stash][0] != 1:
        return False
    # Only the AUTO_MERGE ref precedes the stash ref and its log records.
    parts = [{k: combined[k] for k in ('version', 'width', auto)}, combined.copy()]
    del parts[1][auto]
    parts[1][stash] = (0, *combined[stash][1:])
    for update, part in zip((first, last), parts):
        name = f'0x{update:012x}-0x{update:012x}-SALT.ref'
        if root + name in split:
            return False
        entries.append(name + '\n')
        part['range'] = (update, update)
        split[root + name] = permissions, part
    split[stack] = mode, ''.join(entries).encode()
    return split == actual


def compacted_fetch(expected, actual):
    # Only the final symbolic remote HEAD and its log may move into the preceding table.
    root = 'repo/.git/reftable/'
    stack = root + 'tables.list'
    merged = expected.copy()
    mode, names = merged[stack]
    if len(names.splitlines()) != 2:
        return False
    base, head = names.decode().splitlines()
    permissions, table = merged.pop(root + base)
    other, tail = merged.pop(root + head)
    first, end = table['range']
    update = end + 1
    ref = ('ref', b'refs/remotes/origin/HEAD')
    log = ('log', ref[1], update)
    if (permissions != other or ref in table or log in table or tail['range'] != (update, update)
            or tail.get(ref) != (0, 3, b'refs/remotes/origin/main')
            or set(tail) != {'version', 'width', 'range', ref, log}
            or any(table[key] != tail[key] for key in ('width', 'version'))):
        return False
    name = f'0x{first:012x}-0x{update:012x}-SALT.ref'
    merged[stack] = mode, (name + '\n').encode()
    merged[root + name] = permissions, table | {'range': (first, update), ref: (update - first, *tail[ref][1:]), log: tail[log]}
    return merged == actual


def retry_difference(r, writer, path, changed, expected, actual):
    log = 'repo/.git/logs/HEAD'
    if writer == 'mergetool' and path == '.git/index.lock' and hasattr(r, 'merge_backup'):
        if expected.keys().isdisjoint(r.merge_backup) and actual == expected | r.merge_backup:
            return 'merge-backup'
    if writer == 'difftool-writeback' and path in ('.fori-new-#', TOOL_OUTPUT) and hasattr(r, 'retained_edit'):
        if expected.keys().isdisjoint(r.retained_edit) and actual == expected | r.retained_edit:
            return 'tool-images'
    if (r is not None and writer in ('reset-merge', 'reset-keep') and r.exe == r.upstream
            and path == '.git/logs/refs/heads/main' and changed == [log]):
        mode, lines = expected[log]
        if actual[log] == (mode, lines + lines.splitlines(keepends=True)[-1]):
            return 'reset-log'
    if (writer in TRACKING_FETCH and getattr(r, 'tracking_published', False)
            and path in ('.git/reftable/tmp', '.git/reftable/tables.list.lock') and compacted_fetch(expected, actual)):
        return 'fetch-compaction'
    if (writer == 'stash-pop' and getattr(r, 'pop_committed', False)
            and path.startswith('.git/reftable/') and uncompacted_pop(expected, actual)):
        return 'pop-compaction'
    if not hasattr(r, 'first_stash'):
        return None
    if writer in STASH_PUSH + ('stash-save',):
        return stash_difference(r, expected, actual, path)
    index = 'repo/.git/index'
    if writer in STASH_POP + ('stash-pop',) and path == '.git/index.lock' and changed == [index]:
        mode, before = expected[index]
        after = actual[index][1]
        if (actual[index][0] == mode and after['checksum'] and r.run('show :two').stdout == b'saved\n'
                and (r.root/'two').read_bytes() == b'saved\n' and not r.git('ls-files -u')):
            def other(entries):
                result = {}
                for k, v in entries.items():
                    if isinstance(k, tuple) and k[-1] == b'TREE':
                        continue  # Staging changes the derived cache tree too.
                    if isinstance(k, int) and v['path'] == b'two':
                        v = {f: v[f] for f in ('path', 'mode', 'flags', 'stage')}
                    result[k] = v
                return result
            if other(before) == other(after):
                return 'pop-staged'


def compare_retry(expected, actual, r=None, writer=None, site=None):
    changed = sorted(key for key in expected.keys() | actual.keys() if expected.get(key) != actual.get(key))
    if changed:
        reason = retry_difference(r, writer, site[2], changed, expected, actual) if site else None
        if not reason:
            raise RuntimeError(('retry differs from uninterrupted run', changed))
        print('accepted retry difference', writer, site, reason, ACCEPTED_RETRY[reason], flush=True)
    else:
        print('PASS retry state', writer, site, flush=True)


def volume_transition(r, index, tip):
    # Capture before status or continuation can refresh the interrupted index.
    space = os.statvfs(r.root)
    try:
        size = (r.root/'three').lstat().st_size
    except FileNotFoundError:
        size = None
    return {'available': space.f_bavail * space.f_frsize, 'three_bytes': size,
            'tracked': bool(r.git('ls-files --stage -- three')), 'original_head': r.oid() == tip,
            'original_index': (r.dot/'index').read_bytes() == index,
            'local_edit': (r.root/'two').read_bytes() == b'local edit\n'}


def volume_index(r, prior, current):
    # The two old entries stay staged exactly as before. Only three is new.
    from state import index
    algo = r.git('rev-parse --show-object-format').decode()
    old_stats, new_stats = [], []
    before = index(prior, r.root, algo, old_stats)
    after = index(current, r.root, algo, new_stats)
    if (before['version'] != 2 or not before['checksum'] or before[0]['path'] != b'one'
            or before[1]['path'] != b'two' or before[1]['flags'] != (3, None)):
        raise RuntimeError('unexpected volume index input')
    tree = r.oid('topic^{tree}')
    target = (r.root/'three').lstat()
    added = dict(path=b'three', stage=0, flags=(5, None), mode='0o100644', oid=r.oid('topic:three'),
                 stat=('match',)*8, metadata=(target.st_uid, target.st_gid, target.st_size))
    extensions = [key for key in after if isinstance(key, tuple)]
    if len(extensions) != 1 or extensions[0][2] != b'TREE':
        raise RuntimeError('wrong volume retry extensions')
    expected = {'version': 2, 'checksum': True, 0: before[0], 1: added, 2: before[1],
                extensions[0]: (((b'', 3, 0, tree),), b'\x003 0\n'+bytes.fromhex(tree))}
    if after != expected or new_stats[::2] != old_stats:
        raise RuntimeError('wrong volume retry index')


def volume_recovered(r, writer, tip, original, retry):
    """Check the complete successful files-backend transition, not just HEAD."""
    from pathlib import Path
    import io_errors
    checkout = writer == 'smudge'
    if not checkout and writer not in ('reset-keep', 'reset-merge'):
        raise RuntimeError(('unexpected volume recovery', writer))
    stdout = b'M\ttwo\n' if checkout else b''
    if retry.returncode or retry.stdout != stdout:
        raise RuntimeError(('wrong volume retry output', writer, retry.returncode, retry.stdout[:120]))
    actual = io_errors.physical_tree(r.root)
    expected = original.copy()
    old, new = tip.encode(), r.published.encode()
    ident = r.git('var GIT_COMMITTER_IDENT')
    message = b'checkout: moving from main to topic' if checkout else b'reset: moving to topic'
    record = old+b' '+new+b' '+ident+b'\t'+message+b'\n'

    def published(name, data, template=None):
        path = Path(name)
        entry = actual.get(path)
        source = Path(template) if template else path
        if (entry is None or entry[2:] != (original[source][2], 1, data)
                or (template and path in original)):
            raise RuntimeError(('wrong volume publication', writer, name))
        expected[path] = entry

    published('three', b'THREE\n' if checkout else b'three\n', 'one')
    published('.git/logs/HEAD', original[Path('.git/logs/HEAD')][-1]+record)
    if checkout:
        published('.git/HEAD', b'ref: refs/heads/topic\n')
    else:
        published('.git/ORIG_HEAD', old+b'\n', '.git/HEAD')
        published('.git/refs/heads/main', new+b'\n')
        published('.git/logs/refs/heads/main', original[Path('.git/logs/refs/heads/main')][-1]+record)
    index = Path('.git/index')
    if index not in actual or actual[index][2:4] != (original[index][2], 1):
        raise RuntimeError('missing or shared volume retry index')
    volume_index(r, original[index][-1], actual[index][-1])
    expected[index] = actual[index]
    if actual != expected:
        changed = sorted(str(k) for k in actual.keys() | expected.keys() if actual.get(k) != expected.get(k))
        raise RuntimeError(('changed unrelated volume files', writer, changed))


def volume_refused(writer, initial, retry, first, last, original, interrupted, final):
    """Verify the separate Git retry refused class, never a successful retry."""
    from pathlib import Path
    import stat
    target = Path('three')
    if writer in ('reset-keep', 'reset-merge'):
        status = 128
        message = (b"error: Untracked working tree file 'three' would be overwritten by merge.\n"
                   b"fatal: Could not reset index file to revision 'topic'.\n")
    elif writer == 'smudge':
        status = 1
        message = (b'error: The following untracked working tree files would be overwritten by checkout:\n\tthree\n'
                   b'Please move or remove them before you switch branches.\nAborting\n')
    else:
        raise RuntimeError(('unexpected volume refusal', writer))
    if (initial.returncode != 128 or initial.stdout or b'error: unable to write file three' not in initial.stderr.splitlines()
            or retry.returncode != status or retry.stdout or retry.stderr != message):
        raise RuntimeError(('wrong Git volume refusal', writer, initial.returncode, retry.returncode, retry.stderr[:240]))
    # Require at least a MiB free for this six-byte checkout after filler release.
    for image in (first, last):
        if (image['available'] < 1024**2 or image['three_bytes'] != 0 or image['tracked']
                or not image['original_head'] or not image['original_index'] or not image['local_edit']):
            raise RuntimeError(('wrong volume refusal state', writer, image))
    entry = interrupted.get(target)
    if (not entry or not stat.S_ISREG(entry[2]) or entry[3:] != (1, b'') or target in original
            or interrupted != original | {target: entry} or final != interrupted):
        raise RuntimeError(('changed volume refusal files', writer))


def disk_state(r, writer):
    if writer == 'fetch':
        remote = r.git('for-each-ref --format=%(objectname) refs/remotes/origin/main').decode()
        if remote and remote != r.incoming:
            raise RuntimeError('unexpected fetched tip')
        head = r.dot/'FETCH_HEAD'
        row = head.read_bytes().split(b'\t', 1)[0] if head.exists() else None
        if row and row != r.incoming.encode():
            raise RuntimeError('unexpected FETCH_HEAD')
        return {'remote': remote[:10], 'FETCH_HEAD': row and row[:10]}
    if writer == 'gc-full':
        r.git('commit-graph verify')
        return {'packs': len(list(r.packs.glob('*.pack'))), 'indexes': len(list(r.packs.glob('*.idx')))}
    if writer not in ('linked-add', 'clone-local'):
        return {'HEAD': r.oid()[:10]}
    dest = r.base/('linked' if writer == 'linked-add' else 'copy')
    if (dest/'.git').exists():
        r.git('fsck --full --strict', cwd=dest)
    return {'checkout': {p.name: p.stat().st_size for p in dest.iterdir() if p.name != '.git'} if dest.exists() else None,
            'gitfile': (dest/'.git').exists(), 'registration': (r.dot/'worktrees/linked').exists()}


def recovery(r, writer):
    # A dangling object is not a recovery plan. Read the original bytes through
    # a name the user can actually use, including the stash's third parent.
    if writer == 'module-absorb':
        if (r.root/'sub/two').read_bytes() != b'local edit\n':
            raise RuntimeError('lost child work')
        if (r.root/'sub/.git').is_dir():
            if r.git('-C sub rev-parse HEAD') != r.private_tip:
                raise RuntimeError('lost original child tip')
        else:
            check_child(r)
            if not (r.root/'sub/.git').is_file():
                return '.git/modules/sub'
        return None
    if writer == 'sparse-dirty':
        if (r.root/'outside/dirty').read_bytes() != b'local edit\n':
            raise RuntimeError('lost excluded dirty file')
        return None
    if writer not in LOCAL_WRITERS:
        return None
    if writer in STASH_PUSH + STASH_POP:
        expected = [('two', b'saved\n', ':two'), ('extra', b'untracked edit\n', '^3:extra')]
        names = ['stash']
    else:
        expected = [('two', b'local edit\n', ':two')]
        names = {'checkout-merge': ['CHECKOUT_AUTOSTASH_HEAD', 'stash'],
                 'merge-autostash': ['MERGE_AUTOSTASH', 'stash'],
                 'pull-auto': ['MERGE_AUTOSTASH', 'stash'], 'rebase-auto': ['stash']}.get(writer, [])
    missing = [(data, spec) for path, data, spec in expected
               if not (r.root/path).is_file() or (r.root/path).read_bytes() != data]
    if not missing:
        return None
    if writer == 'rebase-auto':
        marker = r.dot/'rebase-merge/autostash'
        if marker.exists() and r.run(['show', marker.read_text().strip() + ':two']).stdout == b'local edit\n':
            return 'rebase-merge/autostash'
    if 'stash' in names and r.run('rev-parse --verify refs/stash').returncode == 0:
        names.extend(r.git('reflog show --format=%gD stash').decode().splitlines())
    for name in names:
        if all(r.run(['show', name + spec]).stdout == data for _, data, spec in expected):
            return name
    raise RuntimeError(('lost local edit', writer, missing))


def pending_edit(r, writer):
    if writer == 'rebase-auto':
        path = r.dot/'rebase-merge/autostash'
        return path.read_bytes().strip() if path.exists() else None
    name = 'CHECKOUT_AUTOSTASH_HEAD' if writer == 'checkout-merge' else 'MERGE_AUTOSTASH'
    marker = r.run(['rev-parse', '--verify', name])
    return marker.stdout.strip() if not marker.returncode else None


def check_advice(r, writer, location, result, phase, diagnostics):
    required = []
    if writer in STASH_PUSH + STASH_POP:
        tip = r.run('rev-parse --verify refs/stash')
        if not tip.returncode:
            oid = tip.stdout.strip()
            if writer in STASH_PUSH and phase == 'before':
                r.saved_entry = oid
            required = [b'stash@{0}', oid, b'git stash apply ' + oid]
            if writer in STASH_POP:
                if oid.decode() != r.selected:
                    raise RuntimeError('selected stash changed')
                required.append(b'entry kept')
    elif writer in NATIVE_RECOVERY:
        oid = pending_edit(r, writer)
        if oid and writer == 'rebase-auto':
            required = [b'rebase-merge/autostash', b'git stash apply']
        elif oid:
            name = b'CHECKOUT_AUTOSTASH_HEAD' if writer == 'checkout-merge' else b'MERGE_AUTOSTASH'
            required = [name, oid, b'git stash apply ' + oid]
    if phase == 'before' and writer in ('mv-batch', 'module-move', 'module-move-dir'):
        names = r.edits if writer == 'mv-batch' else r.modules
        required = [('out/' + name).encode() for name in names if not (r.root/name).exists()]
    if location and not required:
        required = [location.encode()]
    missing = [token for token in required if token not in result.stderr + result.stdout]
    if missing:
        diagnostics.append((phase, missing, result.stderr[:120]))


def check_images(r, result, injected):
    # Missing stage two deliberately leaves all three inspection files on refusal.
    images = {p: p.read_bytes() for p in r.root.glob('.merge_file_*')}
    if (r.root/'two').read_bytes() != b'left\ncommon\nb\n' or not set(images.values()) <= r.images:
        raise RuntimeError('damaged merge input or inspection file')
    if injected:
        if result.returncode != 128 or len(images) >= 3:
            raise RuntimeError('ignored inspection file injection')
        r.partial = images
    else:
        prior = getattr(r, 'partial', {})
        if (result.returncode != 1 or b'does not exist at stage 2' not in result.stderr
                or not prior.items() <= images.items() or len(images) != len(prior) + 3
                or {images[p] for p in images.keys() - prior.keys()} != r.images):
            raise RuntimeError('missing inspection files or wrong merge refusal')


def check_local(r, writer):
    if writer == 'repack-rollup':
        r.git('multi-pack-index verify')
        chain = (r.packs/'multi-pack-index.d/multi-pack-index-chain').read_text().splitlines()
        if chain == r.layers and not all(p.is_file() and p.with_suffix('.idx').is_file() for p in r.sources):
            raise RuntimeError('retired inputs before rollup publication')
    if writer == 'repack-cruft' and r.git('cat-file blob ' + r.unreachable) != b'cruft':
        raise RuntimeError('lost cruft object')
    if writer == 'difftool-writeback':
        images = [r.root/'two', *r.root.glob('.fori-old-*')]
        if not any(p.is_file() and p.read_bytes() in (b'local edit\n', b'tool edit\n') for p in images):
            raise RuntimeError('lost difftool worktree input')
        if (r.base/'edited').exists() and not any(p.read_bytes() == b'tool edit\n' for p in r.base.rglob('two') if p.is_file()):
            raise RuntimeError('lost completed tool edit')
    elif writer == 'sparse-mv':
        if not any(p.is_file() and p.read_bytes() == b'local edit\n' for p in (r.root/'sub/dir/e', r.root/'outside/dir/e')):
            raise RuntimeError('lost sparse edit')
    elif writer == 'rerere-replay':
        if (r.root/'two').read_bytes() not in (r.conflict, b'resolved\n') or r.recorded.read_bytes() != b'resolved\n':
            raise RuntimeError('lost conflict or recorded resolution')
    elif writer == 'multi-pick':
        todo = r.dot/'sequencer/todo'
        if todo.exists() and todo.read_bytes() not in r.todos:
            raise RuntimeError(('torn sequencer todo', todo.read_bytes()))
    elif writer == 'apply-create':
        if (r.root/'three').exists() and (r.root/'three').read_bytes() != b'created\n':
            raise RuntimeError('partial patch creation')
    elif writer == 'apply-link':
        if str((r.root/'pointer').readlink()) not in ('one', 'two'):
            raise RuntimeError('lost patch symlink')
    elif writer == 'apply-rename':
        if not any(p.is_file() and p.read_bytes() == b'local edit\n' for p in (r.root/'two', r.root/'moved')):
            raise RuntimeError('lost patch rename source')
    elif writer == 'mv-batch':
        for name in ('two', 'three'):
            if not any(p.is_file() and p.read_bytes() == r.edits[name] for p in (r.root/name, r.root/'out'/name)):
                raise RuntimeError('lost unstaged batch source ' + name)
    elif writer in ('module-move', 'module-move-dir'):
        for name in r.modules:
            admin = '--git-dir=.git/modules/' + name + ' --work-tree=. '
            if r.git(admin + 'rev-parse HEAD') != r.private_tip:
                raise RuntimeError('lost module tip ' + name)
            r.git(admin + 'fsck --full --strict')
            if not any(p.is_file() and p.read_bytes() == b'child edit\n' for p in (r.root/name/'two', r.root/'out'/name/'two')):
                raise RuntimeError('lost child edit ' + name)
    elif writer == 'module-rm-embedded' and (r.root/'sub/.git').is_dir():
        if r.git('-C sub rev-parse HEAD') != r.private_tip:
            raise RuntimeError('lost embedded commit')
        r.git('-C sub fsck --full --strict')
    elif writer in ('module-rm', 'module-rm-populated', 'module-rm-embedded'):
        check_child(r)
    elif writer == 'apply-work' and (r.root/'two').read_bytes() not in (b'two\nlocal edit\n', b'patched\nlocal edit\n'):
        raise RuntimeError('lost unstaged patch context')
    elif writer == 'clean-dir' and (r.root/'outside').read_bytes() != b'keep\n':
        raise RuntimeError('followed link during clean')


def check_child(r):
    # The configured child worktree can already be gone.
    child = '--git-dir=.git/modules/sub --work-tree=. '
    if r.git(child + 'rev-parse HEAD') != r.private_tip:
        raise RuntimeError('lost unpublished submodule commit')
    r.git(child + 'fsck --full --strict')


def check_publication(r, writer):
    if writer in ('checkout-merge', 'merge-autostash', 'pull-auto', 'rebase-auto'):
        if not r.git('ls-files -u -- two') or r.git('show stash:two') != b'local edit':
            raise RuntimeError('missing conflicted autostash')
    elif writer in STASH_PUSH:
        if hasattr(r, 'saved_entry') and r.saved_entry not in r.git('reflog show --format=%H stash').splitlines():
            raise RuntimeError('retry lost the original saved entry')
        if (r.root/'extra').exists() or (r.root/'two').read_bytes() != b'two\n' or not recovery(r, writer):
            raise RuntimeError('incomplete untracked stash')
    elif writer in STASH_POP:
        if r.git('for-each-ref refs/stash') or recovery(r, writer):
            raise RuntimeError('incomplete untracked pop')
    elif writer in ('reset-keep', 'reset-merge'):
        if (r.root/'three').read_bytes() != b'three\n' or r.oid(':three') != r.oid('topic:three'):
            raise RuntimeError('incomplete transition')
    elif writer == 'sparse-dirty':
        if (r.root/'outside/clean').exists() or r.git('ls-files -t outside/clean') != b'S outside/clean':
            raise RuntimeError('missing sparse eviction')
    elif writer == 'module-absorb':
        if not (r.root/'sub/.git').is_file() or r.git('-C sub rev-parse HEAD') != r.private_tip:
            raise RuntimeError('incomplete absorption')
    elif writer in ('stash-pop', 'stash-drop'):
        if r.git('rev-parse refs/stash') != r.older or r.git('reflog show --format=%H stash') != r.older:
            raise RuntimeError('did not remove exactly the selected stash')
    elif writer in CHECKOUT_HEAD:
        symbolic = r.run('symbolic-ref -q HEAD')
        attachment = (1, b'') if writer == 'checkout-detach' else (0, b'refs/heads/topic\n')
        expected = b'THREE\n' if writer == 'smudge' else r.git('show HEAD:three') + b'\n'
        if ((symbolic.returncode, symbolic.stdout) != attachment or r.oid() != r.oid('topic')
                or r.oid(':three') != r.oid('HEAD:three') or (r.root/'three').read_bytes() != expected):
            raise RuntimeError('incomplete topic checkout')
    elif writer == 'module-fetch':
        if (r.git('rev-parse origin/main') != r.fetched or r.git('rev-parse FETCH_HEAD') != r.fetched
                or r.git('-C sub rev-parse origin/main') != r.fetched):
            raise RuntimeError('incomplete recursive fetch')
        r.git('-C sub fsck --full --strict')
    elif writer == 'fetch-shallow':
        if (r.dot/'shallow').read_text().splitlines() != [r.incoming] or r.oid('origin/main') != r.incoming:
            raise RuntimeError('missing fetch boundary')
    elif writer == 'repack-cruft':
        if not list(r.packs.glob('*.mtimes')):
            raise RuntimeError('missing cruft ages')
    elif writer == 'repack-rollup':
        chain = (r.packs/'multi-pack-index.d/multi-pack-index-chain').read_text().splitlines()
        if len(chain) != 1 or chain == r.layers or len(list(r.packs.glob('*.pack'))) != 1:
            raise RuntimeError('missing incremental rollup')
    elif writer in ('index-thin', 'index-keep'):
        pack, = r.packs.glob('*.pack')
        r.git(['verify-pack', pack.with_suffix('.idx')])
        if writer == 'index-keep' and pack.with_suffix('.keep').read_bytes() != b'fixture\n':
            raise RuntimeError('missing kept pack')
        if writer == 'index-thin':
            if int.from_bytes(pack.read_bytes()[8:12], 'big') != r.thin_count + 1:
                raise RuntimeError('missing appended thin base')
            r.git('cat-file -e ' + r.target_blob)
    elif writer == 'module-add':
        if (r.git('rev-parse :sub') != r.git('-C sub rev-parse HEAD')
                or r.git('show :.gitmodules') != (r.root/'.gitmodules').read_bytes().rstrip(b'\n')):
            raise RuntimeError('incomplete submodule registration')
    elif writer in ('merge-index', 'merge-one-file'):
        if (r.root/'three').read_bytes() != b'two\n' or r.oid(':three') != r.oid(':two') or r.git('ls-files -u'):
            raise RuntimeError('incomplete stage-three addition')
    elif writer == 'merge-content':
        if (r.root/'two').read_bytes() != b'left\ncommon\nright\n' or r.git('show :two') != b'left\ncommon\nright':
            raise RuntimeError('missing content merge')
    elif writer == 'reset-hard':
        if (r.root/'two').read_bytes() != b'two\n' or r.oid(':two') != r.oid('HEAD:two'):
            raise RuntimeError('incomplete hard reset')
    elif writer == 'packed-refs':
        if r.git('for-each-ref refs/heads/packed'):
            raise RuntimeError('packed branch still present')
    elif writer == 'fetch':
        if r.oid('refs/remotes/origin/main') != r.incoming or r.oid('FETCH_HEAD') != r.incoming:
            raise RuntimeError('did not publish fetched tip')
    elif writer == 'linked-remove':
        if os.path.lexists(r.base/'linked') or os.path.lexists(r.dot/'worktrees/linked') or any(r.dot.glob('.fori-stage-*')):
            raise RuntimeError('incomplete worktree retirement')
    elif writer in ('linked-add', 'clone-local'):
        dest = r.base/('linked' if writer == 'linked-add' else 'copy')
        if r.git('rev-parse HEAD', cwd=dest).decode() != r.b or r.git('status --porcelain', cwd=dest):
            raise RuntimeError('incomplete checkout')
        r.git('fsck --full --strict', cwd=dest)
    elif writer == 'mv-batch':
        for name in r.edits:
            if (r.root/name).exists() or r.git('ls-files -- ' + name) or r.oid(':out/'+name) != r.oid('HEAD:'+name):
                raise RuntimeError('incomplete batch move ' + name)
    elif writer in ('module-move', 'module-move-dir'):
        for name in r.modules:
            dest = 'out/' + name
            if ((r.root/name).exists() or r.git('ls-files -- ' + name) or r.git('rev-parse :'+dest) != r.private_tip
                    or r.git('-C ' + dest + ' rev-parse HEAD') != r.private_tip
                    or r.git('config -f .gitmodules submodule.'+name+'.path') != dest.encode()):
                raise RuntimeError('incomplete module move ' + name)
        r.git('diff --exit-code -- .gitmodules')
    elif writer in ('module-rm', 'module-rm-populated', 'module-rm-embedded'):
        if (r.root/'sub').exists() or r.git('ls-files -- sub') or (r.root/'.gitmodules').read_bytes().strip():
            raise RuntimeError('incomplete submodule removal')
    elif writer == 'difftool' and (r.root/'out/observed').read_bytes() != r.run('show HEAD:two').stdout:
        raise RuntimeError('incomplete diff tool output')
    elif writer == 'difftool-writeback' and (r.root/'two').read_bytes() != b'tool edit\n':
        raise RuntimeError('tool edit not published')
    elif writer == 'merge-driver':
        if ((r.root/'two').read_bytes() != b'resolved\n' or r.git('ls-files -u')
                or r.oid(':two') != r.oid('AUTO_MERGE:two') or r.run('show :two').stdout != b'resolved\n'
                or r.oid('MERGE_HEAD') != r.oid('side') or r.oid('ORIG_HEAD') != r.oid()):
            raise RuntimeError('incomplete driver merge publication')
    elif writer == 'rerere-replay' and (r.root/'two').read_bytes() != b'resolved\n':
        raise RuntimeError('missing resolution')
    elif writer == 'multi-pick':
        if (r.dot/'sequencer').exists() or any(r.oid(':' + f) != r.oid('side:' + f) for f in ('three', 'four')):
            raise RuntimeError('incomplete multi-pick')
    elif writer == 'sparse-mv':
        if ((r.root/'sub/dir').exists() or (r.root/'outside/dir/f').exists()
                or r.git('ls-files -t -- outside/dir') != b'H outside/dir/e\nS outside/dir/f'
                or any(r.oid(':outside/dir/' + f) != r.oid('HEAD:sub/dir/' + f) for f in ('e', 'f'))):
            raise RuntimeError('incomplete sparse move')
    elif writer == 'apply-create' and (r.root/'three').read_bytes() != b'created\n':
        raise RuntimeError('missing patch creation')
    elif writer == 'apply-delete' and (r.root/'two').exists():
        raise RuntimeError('missing patch deletion')
    elif writer == 'apply-link' and str((r.root/'pointer').readlink()) != 'two':
        raise RuntimeError('wrong patch symlink')
    elif writer == 'apply-rename' and (r.root/'two').exists():
        raise RuntimeError('old patch name still present')
    elif writer == 'apply-ancestor':
        from unittest.mock import patch
        with patch.dict(r.env, GIT_INDEX_FILE=str(r.root/'out/ancestor')):
            if r.oid(':two') != r.oid('HEAD:two'):
                raise RuntimeError('incomplete ancestor index')
    elif writer == 'clean-dir' and (r.root/'junk').exists():
        raise RuntimeError('incomplete clean')
    elif writer == 'apply-work' and (r.root/'two').read_bytes() != b'patched\nlocal edit\n':
        raise RuntimeError('incomplete patch')
    elif writer == 'http-fetch':
        r.git('verify-pack -v .git/objects/pack/pack-' + r.pack_id + '.idx')
    elif writer in ('diff-output', 'log-output', 'shortlog-output'):
        if r.output.read_bytes() != r.expected_output:
            raise RuntimeError('incomplete output')
    elif writer in ('merge-file', 'merge-file-linked') and (r.root/'out/local').read_bytes() != b'new\n':
        raise RuntimeError('missing merge result')
    elif writer == 'repack-bitmap':
        r.git('rev-list --test-bitmap HEAD')
    elif writer == 'config-set' and r.git('config trial.value') != b'saved':
        raise RuntimeError('missing config update')


def check_rebase_restart(r, original, receipts):
    # The detach may be visible even when the following compaction failed.
    if r.oid() != r.published or r.oid('main') != original:
        return
    journal = r.dot/'rebase-merge'
    for name, expected in [('head-name', 'refs/heads/main'), ('orig-head', original), ('onto', r.published)]:
        if (journal/name).read_text().strip() != expected:
            raise RuntimeError(('lost rebase restart state', name))
    p = r.run('rebase --continue', exe=r.exe)
    if (p.returncode or journal.exists() or r.git('symbolic-ref HEAD') != b'refs/heads/main'
            or r.oid('main') != r.published or r.oid('keep-tip') != original):
        raise RuntimeError(('failed to resume original branch', p.returncode, p.stderr[:160]))
    check_acknowledged(r, receipts, 'rebase-ff')
    r.git('fsck --full --strict')


def check_listed_tables(r, admin=''):
    from state import TABLE
    tables = r.dot/admin/'reftable'
    manifest = tables/'tables.list'
    if tables.is_symlink() or manifest.is_symlink():
        raise RuntimeError('redirected reftable inventory')
    if admin == 'modules/sub' and r.git('-C sub rev-parse --show-ref-format') == b'files':
        if manifest.exists():
            raise RuntimeError('unexpected table list in files child')
        if not tables.exists():
            return
        listed = []
    else:
        if not manifest.is_file():
            raise RuntimeError('missing or non-regular table list')
        listed = manifest.read_text().splitlines()
    ranges = set()
    for name in listed:
        match = TABLE.fullmatch(os.fsencode(name))
        if not match or match[1] in ranges:
            raise RuntimeError('invalid or duplicate table range')
        ranges.add(match[1])
    # Snapshot normalization can hide two different salts for the same update range.
    present = set()
    for path in tables.iterdir():
        if not path.name.endswith('.ref'):
            continue
        if path.is_symlink() or not path.is_file():
            raise RuntimeError('non-regular reftable')
        present.add(path.name)
    if present - set(listed):
        raise RuntimeError('failed list publication stranded a table')
    if len(present) != len(listed):
        raise RuntimeError('missing or duplicate listed table')


def check_locks(r):
    stale = sorted(str(p.relative_to(r.base)) for pattern in ('*.lock', 'gc.pid') for p in r.base.rglob(pattern))
    if stale:
        raise RuntimeError(('stale locks', stale))


def check_peer(r, writer, tip, interrupted):
    if writer not in ('push', 'send-pack'):
        return
    peer = r.base / 'source'
    if r.git('rev-parse main', cwd=peer).decode() != r.b:
        raise RuntimeError('lost receiving branch')
    actual = r.git('for-each-ref --format=%(objectname) refs/heads/published', cwd=peer).decode()
    if actual not in ({'', tip} if interrupted else {tip}):
        raise RuntimeError(('unexpected remote tip', actual))
    r.git('fsck --full --strict', cwd=peer)


def pack_input(r, ids):
    # r.git strips trailing newlines, which can be pack checksum bytes.
    pack = r.run('pack-objects --stdout', ids)
    if pack.returncode:
        raise AssertionError(pack.stderr)
    return pack.stdout


def transfer(r, name):
    source = r.base / 'source'
    if name == 'backfill':
        r.commit('three')
        r.missing = r.oid(':three')
        r.git('rm -q three')
        r.git('commit -qm remove')
    r.git('clone --no-local -q . ../source')
    r.git('remote add origin ../source')
    if name in ('push', 'send-pack'):
        # Wait for receiver maintenance to release its lock before inspecting the peer.
        r.git('config maintenance.autoDetach false', cwd=source)
        r.commit('three')
    elif name in ('pull', 'fetch-pack', 'fetch'):
        (source / 'three').write_text('three\n')
        r.git('add three', cwd=source)
        r.git('commit -qm three', cwd=source)
        r.incoming = r.git('rev-parse HEAD', cwd=source).decode()
        if name == 'pull':
            r.published = r.incoming
    elif name == 'backfill':
        r.git('config remote.origin.promisor true')
        r.git('config remote.origin.partialclonefilter blob:none')
        r.git('config uploadpack.allowFilter true', cwd=source)
        r.git('config uploadpack.allowAnySHA1InWant true', cwd=source)
        ids = r.git('rev-list --objects --no-object-names --all').splitlines()
        present = [oid for oid in ids if oid != r.missing.encode()]
        r.git('pack-objects .git/objects/pack/pack', b'\n'.join(present) + b'\n')
        next(r.packs.glob('*.pack')).with_suffix('.promisor').touch()
        (r.dot / 'objects' / r.missing[:2] / r.missing[2:]).unlink()
    return (IO_COMMANDS if name == 'fetch' else TRANSFER_WRITERS)[name], b''


def prepare(r, name):
    """Return command and stdin. All setup is done by upstream."""
    data = b''
    if name in TRANSFER_WRITERS or name == 'fetch':
        return transfer(r, name)
    if name == 'mv-batch':
        r.commit('three')
        (r.root/'out').mkdir()
        (r.root/'out/two').write_bytes(b'replace\n')
        r.edits = {'two': b'local two\n', 'three': b'local three\n'}
        for path, content in r.edits.items():
            (r.root/path).write_bytes(content)
        return IO_COMMANDS[name], data
    if name in IO_COMMANDS and not name.startswith('module-'):
        if name == trailer_faults.WRITER:
            trailer_faults.prepare(r.root)
        elif name == 'archive-remote':
            (r.root/'out').mkdir()
        elif name in LOCAL_WRITERS:
            if name in STASH_PUSH + STASH_POP:
                (r.root/'two').write_bytes(b'saved\n')
                (r.root/'extra').write_bytes(b'untracked edit\n')
                if name in STASH_POP:
                    r.git('stash push -uqm saved')
                    r.selected = r.oid('stash')
            elif name == 'sparse-dirty':
                (r.root/'outside').mkdir()
                r.commit('outside/clean')
                r.commit('outside/dirty')
                (r.root/'outside/dirty').write_bytes(b'local edit\n')
            else:
                r.git('switch -qc topic')
                if name in ('checkout-merge', 'merge-autostash', 'rebase-auto', 'pull-auto'):
                    (r.root/'two').write_bytes(b'topic\n')
                    r.git('commit -qam change')
                else:
                    r.commit('three')
                r.published = r.oid()
                r.git('switch -q main')
                (r.root/'two').write_bytes(b'local edit\n')
                if name == 'pull-auto':
                    r.git('clone --no-local -qb topic . ../source')
                    r.git('-C ../source branch -f main topic')
                    r.git('remote add origin ../source')
                if name == 'smudge':
                    (r.dot/'info').mkdir(exist_ok=True)
                    (r.dot/'info/attributes').write_text('three filter=mixed\n')
                    r.git(['config', 'filter.mixed.smudge', 'tr a-z A-Z'])
                    r.git(['config', 'filter.mixed.clean', 'tr A-Z a-z'])
                    r.git('config filter.mixed.required true')
        elif name == 'fetch-shallow':
            transfer(r, 'fetch')
        elif name == 'repack-cruft':
            r.unreachable = r.git('hash-object -w --stdin', b'cruft').decode()
            # The cruft sidecar records this object's age, not the fixture commit date.
            os.utime(r.dot/'objects'/r.unreachable[:2]/r.unreachable[2:], (1750000000,) * 2)
        elif name == 'repack-rollup':
            for rev in (b'HEAD^\n', b'HEAD\n^HEAD^\n'):
                r.git('pack-objects --revs .git/objects/pack/pack', rev)
            r.git('prune-packed')
            r.git('multi-pack-index write --incremental')
            r.layers = (r.packs/'multi-pack-index.d/multi-pack-index-chain').read_text().splitlines()
            r.sources = list(r.packs.glob('*.pack'))
            assert len(r.layers) == 1 and len(r.sources) == 2
        elif name == 'index-keep':
            data = pack_input(r, r.git('rev-list --objects --all') + b'\n')
        elif name == 'index-thin':
            body = b''.join(f'line {i}\n'.encode() for i in range(256))
            (r.root/'two').write_bytes(body)
            r.git('commit -qam base')
            r.git('clone --no-local -q . ../source')
            (r.base/'source/two').write_bytes(body + b'new\n')
            r.git('-C ../source commit -qam delta')
            r.target_blob = r.git('-C ../source rev-parse HEAD:two').decode()
            pack = r.run('-C ../source pack-objects --stdout --revs --thin', b'HEAD\n^HEAD^\n')
            assert not pack.returncode and bytes.fromhex(r.oid(':two')) in pack.stdout
            data = pack.stdout
            r.thin_count = int.from_bytes(data[8:12], 'big')
        elif name in ('merge-content', 'merge-images'):
            bodies = (b'a\ncommon\nb\n', b'left\ncommon\nb\n', b'a\ncommon\nright\n')
            ids = [r.git('hash-object -w --stdin', body).decode() for body in bodies]
            r.git('update-index --force-remove two')
            r.git('update-index --index-info', ''.join(
                f'100644 {oid} {i}\ttwo\n' for i, oid in enumerate(ids, 1) if i != 2 or name == 'merge-content').encode())
            if name == 'merge-images':
                r.images = {bodies[0], bodies[2], b'left\ncommon\nright\n'}
            (r.root/'two').write_bytes(bodies[1])
            return ['merge-one-file', *ids, 'two', '100644', '100644', '100644'], data
        elif name == 'merge-file-linked':
            prepare(r, 'merge-file')
            (r.root/'out/alias').hardlink_to(r.root/'out/local')
        elif name == 'commit-amend':
            r.published = r.git('commit-tree HEAD^{tree} -p HEAD~ -m amended').decode()
        elif name in ('stash-pop', 'stash-drop'):
            for text in ('older', 'saved'):
                (r.root/'two').write_text(text + '\n')
                r.git('stash push -qm ' + text)
            r.older = r.git('rev-parse stash@{1}')
            if name == 'stash-pop':
                # A racy, unchanged sibling otherwise adds a random final status write.
                os.utime(r.root/'one', (1000000000, 1000000000))
                r.git('update-index --refresh')
        elif name in ('checkout-topic', 'checkout-detach'):
            r.git('switch -qc topic')
            r.published = r.commit('three')
            r.git('switch -q main')
        elif name == 'reset-hard':
            (r.root/'two').write_text('dirty\n')
            r.git('add two')
        elif name == 'repack-bitmap':
            r.git('config core.fsync pack-metadata')
        elif name == 'packed-refs':
            r.git('branch packed')
            r.git('pack-refs --all')
        return IO_COMMANDS[name], data
    if name in HISTORY_WRITERS:
        cmd = HISTORY_WRITERS[name]
        if name == 'filter-branch':
            r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
            empty = r.git('commit-tree HEAD^{tree} -p HEAD -m empty').decode()
            r.git('branch topic ' + empty)
        elif name == 'replay':
            r.git('branch base HEAD~')
            r.git('switch -qc topic base')
            r.commit('three')
            r.git('switch -q main')
        elif name == 'history':
            (r.root / 'three').write_bytes(b'three\n')
            r.git('add three')
            tree = r.git('write-tree').decode()
            r.published = r.git(f'commit-tree {tree} -p HEAD~ -m two').decode()
        else:
            r.git('switch -qc topic')
            r.published = r.commit('three')
            if name == 'quiltimport':
                # Quilt puts a blank line after the subject even without a body.
                r.published = r.git('commit-tree HEAD^{tree} -p HEAD~', b'three\n\n').decode()
                r.git('format-patch -1 --numbered-files -o patches')
                (r.root / 'patches/series').write_text('1\n')
            r.git('switch -q main')
            if name == 'commit-staged':
                r.git('checkout topic -- three')
    elif name in UPKEEP_WRITERS:
        cmd = UPKEEP_WRITERS[name]
        if name == 'prune-duplicate':
            r.git('repack -a')
        elif name in ('refresh-status', 'refresh-diff'):
            os.utime(r.root / 'two', (1700000000, 1700000000))
        elif name in ('fsck', 'fsck-objects'):
            r.dangling = r.git('hash-object -w --stdin', b'lost\n').decode()
        elif name in ('prune-loose', 'unpack-objects'):
            oid = r.git('hash-object -w --stdin', b'unreferenced\n')
            r.loose = r.dot / 'objects' / oid[:2].decode() / oid[2:].decode()
            if name == 'unpack-objects':
                data = pack_input(r, oid + b'\n')
                r.loose.unlink()
    elif name in MERGE_WRITERS:
        cmd = MERGE_WRITERS[name]
        if name == 'stash-save':
            (r.root / 'two').write_bytes(b'saved\n')
            r.saved = r.git('hash-object two').decode()
        elif name in ('merge-index', 'merge-one-file'):
            theirs = r.oid(':two')
            r.git('update-index --index-info', f'100644 {theirs} 3\tthree\n'.encode())
            cmd = cmd.format(theirs=theirs)
        elif name == 'mergetool':
            r.git('config mergetool.mixed.trustExitCode true')
            r.git(['config', 'mergetool.mixed.cmd', 'cp "$REMOTE" "$MERGED"'])
            ids = [r.git('hash-object -w --stdin', line).decode() for line in (b'base\n', b'local\n', b'remote\n')]
            r.git('update-index --force-remove two')
            r.git('update-index --index-info', ''.join(
                f'100644 {oid} {i}\ttwo\n' for i, oid in enumerate(ids, 1)).encode())
        elif name != 'revert':
            r.git('branch base HEAD~')
            r.git('switch -qc side base')
            r.commit('three')
            if name == 'merge-octopus':
                r.git('switch -qc another base')
                r.commit('four')
            r.git('switch -q main')
    elif name in OUTPUT_WRITERS:
        cmd = OUTPUT_WRITERS[name]
        out = r.root / 'out'
        out.mkdir()
        if name in ('diff-output', 'log-output', 'shortlog-output'):
            flag, = [arg for arg in cmd.split() if arg.startswith('--output=')]
            r.output = r.root / flag.split('=', 1)[1]
            r.expected_output = r.git(cmd.replace(flag, '')) + b'\n'
        elif name == 'difftool':
            r.git(['config', 'difftool.mixed.cmd', 'cat "$REMOTE" >out/observed'])
            r.env['TMPDIR'] = str(out)
        elif name == 'merge-file':
            for side in ('base', 'local', 'remote'):
                (out / side).write_bytes(b'new\n' if side == 'remote' else b'old\n')
        elif name in ('mailsplit', 'mailinfo'):
            data = r.git('format-patch -1 --stdout --no-signature') + b'\n'
    elif name in REF_WRITERS:
        cmd = REF_WRITERS[name]
    elif name in OBJECT_WRITERS:
        cmd = OBJECT_WRITERS[name]
        if name == 'hash-object':
            data = b'new object\n'
        elif name == 'mktree':
            data = f'100644 blob {r.oid(":one")}\trenamed\n'.encode()
        elif name == 'mktag':
            data = (f'object {r.b}\ntype commit\ntag v1\n'
                    'tagger Overlap <test@example.org> 1750000000 +0000\n\ntrial\n').encode()
        elif name in ('pack-objects', 'index-pack'):
            data = r.git('rev-list --objects --all') + b'\n'
            if name == 'index-pack':
                data = pack_input(r, data)
    elif name in PATH_WRITERS:
        cmd = PATH_WRITERS[name]
        if name == 'difftool-writeback':
            r.env['TMPDIR'] = str(r.base)
            (r.root/'two').write_bytes(b'local edit\n')
            r.git(['config', 'difftool.mixed.cmd', 'echo "tool edit" >"$REMOTE/two" && mkdir -p ../edited'])
        elif name == 'external-diff':
            r.env['TMPDIR'] = str(r.base)
            (r.root/'two').write_bytes(b'new\n')
            r.git('commit -qam update')
            r.git(['config', 'diff.external', 'test "$(cat "$2")" = two && test "$(cat "$5")" = new; exit $?;'])
        elif name == 'multi-pick':
            r.git('switch -qc side')
            first = r.commit('three')
            second = r.commit('four')
            r.git('switch -q main')
            lines = [b'pick ' + r.git('rev-parse --short ' + oid) + b' ' + subject + b'\n'
                     for oid, subject in ((first, b'three'), (second, b'four'))]
            r.todos = (b''.join(lines), lines[1])
        elif name in ('merge-driver', 'rerere-replay'):
            r.git('switch -qc side')
            (r.root/'two').write_bytes(b'side\n')
            r.git('commit -qam side')
            r.git('switch -q main')
            (r.root/'two').write_bytes(b'main\n')
            r.git('commit -qam main')
            if name == 'merge-driver':
                (r.dot/'info').mkdir(exist_ok=True)
                (r.dot/'info/attributes').write_text('two merge=mixed\n')
                r.git(['config', 'merge.mixed.driver', DRIVER_CHECK + 'echo resolved >%A'])
            else:
                r.git('config rerere.enabled true')
                if r.run('merge side').returncode != 1:
                    raise AssertionError('expected conflict')
                r.conflict = (r.root/'two').read_bytes()
                (r.root/'two').write_bytes(b'resolved\n')
                r.git('rerere')
                r.recorded, = (r.dot/'rr-cache').glob('*/postimage')
                (r.root/'two').write_bytes(r.conflict)
        elif name == 'sparse-mv':
            for path in ('sub/dir/e', 'sub/dir/f', 'outside/file'):
                file = r.root/path
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_text(path + '\n')
            r.git('add sub outside')
            r.git('commit -qm sparse')
            r.git('sparse-checkout set --cone sub')
            (r.root/'sub/dir/e').write_bytes(b'local edit\n')
        elif name == 'apply-create':
            data = b'diff --git a/three b/three\nnew file mode 100644\n--- /dev/null\n+++ b/three\n@@ -0,0 +1 @@\n+created\n'
        elif name == 'apply-delete':
            data = b'diff --git a/two b/two\ndeleted file mode 100644\n--- a/two\n+++ /dev/null\n@@ -1 +0,0 @@\n-two\n'
        elif name == 'apply-link':
            (r.root/'pointer').symlink_to('one')
            data = (b'diff --git a/pointer b/pointer\nindex 0000000..1111111 120000\n--- a/pointer\n+++ b/pointer\n'
                    b'@@ -1 +1 @@\n-one\n\\ No newline at end of file\n+two\n\\ No newline at end of file\n')
        elif name == 'apply-rename':
            (r.root/'two').write_bytes(b'local edit\n')
            data = b'diff --git a/two b/moved\nsimilarity index 100%\nrename from two\nrename to moved\n'
        elif name == 'clean':
            (r.root / 'junk').write_bytes(b'untracked')
        elif name == 'clean-dir':
            (r.root/'outside').write_bytes(b'keep\n')
            (r.root/'junk').mkdir()
            (r.root/'junk/link').symlink_to('../outside')
        elif name == 'apply':
            data = b'diff --git a/two b/two\n--- a/two\n+++ b/two\n@@ -1 +1 @@\n-two\n+patched\n'
        elif name == 'apply-work':
            (r.root/'two').write_bytes(b'two\nlocal edit\n')
            data = b'--- a/two\n+++ b/two\n@@ -1,2 +1,2 @@\n-two\n+patched\n local edit\n'
        elif name == 'apply-ancestor':
            (r.root/'out').mkdir()
            (r.root/'two').write_bytes(b'patched\n')
            data = r.git('diff --full-index -- two') + b'\n'
        elif name not in ('rm', 'mv'):
            (r.root / 'two').write_bytes(b'changed\n')
            if name in ('reset', 'read-tree', 'write-tree'):
                r.git('add two')
    elif name in ('clone-local', 'clone-claimed'):
        cmd = 'clone --local -q . ../copy'
        if name == 'clone-claimed':
            r.git('clone -q . ../source')
            r.git('-c protocol.file.allow=always submodule add ../source sub')
            r.git('commit -qm sub')
            cmd = ['-c', 'protocol.file.allow=always', 'clone', '--local', '--recurse-submodules',
                   '-q', str(r.root), '../copy']
        r.git('repack -ad')
    elif name.startswith('module-'):
        src = r.base / 'source'
        r.git('clone -q . ../source')
        r.git('config protocol.file.allow always')
        add = ['-c', 'protocol.file.allow=always', 'submodule', 'add', '../source', 'sub']
        if name == 'module-add':
            return add, data
        if name in ('module-rm-embedded', 'module-rm-populated', 'module-move', 'module-move-dir'):
            r.modules = ['group/a', 'group/b'] if name == 'module-move-dir' else ['sub']
            for path in r.modules:
                if name == 'module-rm-embedded':
                    r.git('clone -q ../source sub')
                r.git([*add[:-1], path])
                r.git('-C ' + path + ' commit --allow-empty -qm private')
                r.private_tip = r.git('-C ' + path + ' rev-parse HEAD')
                r.git('add ' + path)
                if name.startswith('module-move'):
                    (r.root/path/'two').write_bytes(b'child edit\n')
            r.git('commit -qm modules')
            if name.startswith('module-move'):
                (r.root/'out').mkdir()
            return IO_COMMANDS[name], data
        if name == 'module-absorb':
            r.git('clone -q ../source sub')
            r.git('-C sub commit --allow-empty -qm private')
            r.private_tip = r.git('-C sub rev-parse HEAD')
            (r.root/'sub/two').write_bytes(b'local edit\n')
            (r.root / '.gitmodules').write_text('[submodule "sub"]\n path = sub\n url = ../source\n')
            r.git('add .gitmodules sub')
            cmd = 'submodule absorbgitdirs sub'
        else:
            r.git(add)
            r.git('commit -qm sub')
            if name == 'module-rm':
                r.git('-C sub commit --allow-empty -qm private')
                r.private_tip = r.git('-C sub rev-parse HEAD')
                r.git('add sub')
                r.git('commit -qm advance')
                r.git('submodule deinit sub')
                cmd = 'rm sub'
            elif name in ('module-deinit', 'module-helper'):
                cmd = 'submodule deinit sub' if name == 'module-deinit' else 'submodule--helper deinit sub'
            elif name == 'module-update':
                r.git('-C sub checkout -q HEAD~')
                cmd = 'submodule update sub'
            else:
                r.git('commit --allow-empty -qm new', cwd=src)
                r.fetched = r.git('rev-parse HEAD', cwd=src)
                r.git(['remote', 'add', 'origin', str(src)])
                cmd = '-c protocol.file.allow=always fetch --recurse-submodules=yes origin'
    elif name == 'linked-add':
        cmd = 'worktree add --detach ../linked HEAD'
    elif name.startswith('linked-'):
        r.git('worktree add -q --detach ../linked HEAD')
        cmd = 'worktree ' + name.split('-')[1] + ' ../linked'
        if name == 'linked-move':
            cmd += ' ../moved'
        elif name == 'linked-repair':
            (r.base / 'linked').rename(r.base / 'moved')
            cmd = 'worktree repair ../moved'
    elif name == 'sparse-set':
        (r.root / 'outside').mkdir()
        r.commit('outside/file')
        cmd = 'sparse-checkout set --cone inside'
    elif name.startswith('config-'):
        r.git('config start.value saved')
        if name == 'config-edit':
            r.env['GIT_EDITOR'] = 'sh -c \'printf "[edited]\\n value = saved\\n" >> "$1"\' editor'
            cmd = 'config --edit'
        else:
            cmd = 'config --rename-section start finish' if name == 'config-rename' else 'config --remove-section start'
    elif name == 'bisect-start':
        r.commit('three')
        cmd = 'bisect start --no-checkout HEAD HEAD~2'
    elif name == 'am-apply':
        data = r.git('format-patch -1 --stdout') + b'\n'
        r.git('reset --hard HEAD~')
        cmd = 'am'
    elif name == 'notes-merge':
        r.git('notes add -m first HEAD~')
        r.git('notes --ref=other add -m second HEAD')
        cmd = 'notes merge other'
    elif name == 'refs-migrate':
        target = 'files' if (r.dot / 'reftable').is_dir() else 'reftable'
        cmd = 'refs migrate --ref-format=' + target
    elif name == 'maintenance-pack':
        cmd = 'maintenance run --task=pack-refs'
    elif name == 'graph-expire':
        r.git('commit-graph write --reachable --split')
        r.commit('three')
        cmd = 'commit-graph write --reachable --split=replace --expire-time=now'
    elif name == 'expire-midx':
        r.git('pack-objects .git/objects/pack/pack', (r.oid(':one') + '\n').encode())
        small = next(r.packs.glob('*.pack'))
        r.git('repack -a')
        large = next(p for p in r.packs.glob('*.pack') if p != small)
        r.git('multi-pack-index write --preferred-pack=' + large.name)
        cmd = 'multi-pack-index expire'
    elif name == 'split-index':
        cmd = 'update-index --split-index'
    elif name == 'store':
        cmd = 'credential-store --file=../test-store store'
        data = b'protocol=https\nhost=fixture.invalid\nusername=example\npassword=fixture\n\n'
    elif name == 'rerere-record':
        r.git('switch -qc side HEAD~')
        (r.root / 'one').write_text('side\n')
        r.git('commit -qam side')
        r.git('switch -q main')
        (r.root / 'one').write_text('main\n')
        r.git('commit -qam main')
        if r.run('merge side').returncode != 1:
            raise AssertionError('expected conflict')
        r.git('config rerere.enabled true')
        cmd = 'rerere'
    elif name == 'import-checkpoint':
        cmd = 'fast-import --quiet --export-marks=../marks'
        data = (b'commit refs/heads/imported\nmark :1\ncommitter Test <test@example.org> 1750000000 +0000\n'
                b'data 4\ntext\n\ncheckpoint\ndone\n')
    else:
        raise ValueError(name)
    return cmd, data
