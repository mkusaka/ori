"""Check private reference images before installation or dry-run handoff."""
import errno
import os

from faults import migration_state
from index_preimages import trace_close
from io_errors import physical_tree, sites
from marker_reservations import generation
from overlap import FORI, GIT, Repo, check
from state import TABLE
from tables import table as decode_table
from writers import prepare


def dry_image(r, command):
    before = physical_tree(r.root)
    result = r.run(command+' --dry-run', exe=r.exe)
    stage, = r.dot.glob('ref_migration.*')
    check(not result.returncode and not result.stderr and os.fsencode(stage.name) in result.stdout,
          ('failed dry run', result))
    image = {}
    for path, (_, _, mode, links, data) in physical_tree(stage).items():
        if data is None:
            continue
        check(links == 1, ('shared dry-run draft', path))
        if TABLE.fullmatch(os.fsencode(path.name)):
            path = path.with_name('member')
            data = decode_table(data)
        elif path.name == 'tables.list':
            member = data.removesuffix(b'\n')
            check(data.endswith(b'\n') and TABLE.fullmatch(member) and (stage/'reftable'/os.fsdecode(member)).is_file(),
                  'invalid dry-run manifest')
            data = TABLE.sub(rb'\1SALT.ref', data)
        check(path not in image, 'duplicate dry-run file')
        image[path] = mode, data
    stage.rename(r.base/'preview')
    check(physical_tree(r.root) == before and image, 'dry run changed source or omitted preview')
    return image


def completed(r, command, original):
    result = r.run(command, exe=r.exe)
    check(not result.returncode and not result.stdout and not result.stderr, ('migration failed', result))
    check(r.git('rev-parse --show-ref-format') == command.split('=')[-1].encode(), 'wrong migrated format')
    check(migration_state(r) == original and not list(r.dot.glob('ref_migration.*')),
          'changed refs, reflogs or left a migration stage')
    r.git('fsck --full --strict')


def disputed(r, command, leaf, action, *, dry=False, error=False):
    initial = physical_tree(r.root)
    alias = r.base/'peer'
    expected = {}
    late = action.startswith('close-')
    trace_close(r)
    hit = r.base/'injected'
    if error:
        # An edit, not a hard link: require the original name on the failed close.
        r.trace = dict(r.trace, OV_IO_OP='close', OV_IO_LEAF=str(r.dot/'ref_migration.*'/leaf),
                       OV_IO_NTH='1', OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit))

    def change():
        stage, = r.dot.glob('ref_migration.*')
        path = stage/leaf
        check(bool(path.read_bytes()) == late and path.stat().st_nlink == 1, ('wrong draft phase', leaf, action))
        if action.endswith('link'):
            os.link(path, alias)
        elif action == 'replace':
            path.rename(alias)
            path.write_bytes(b'peer\n')
        else:
            path.write_bytes(b'peer\n')
        if alias.exists():
            expected[alias] = generation(alias)
        expected[path] = generation(path)

    gate = ('index-close /' if late else 'after-create /')+leaf
    args = command+' --dry-run' if dry else command
    result = r.overlap(args, gate, 'rev-parse HEAD', pause_candidate=True, receipt=change,
                       success=(False, True), expected_status=128)
    check(result == (128, 0) and not r.errors, (command, action, result, r.errors, r.gated_stderr))
    stage, = r.dot.glob('ref_migration.*')
    check(b'warning: retained migration stage: '+os.fsencode(stage)+b'\n' in r.gated_stderr,
          ('missing stage location', r.gated_stderr))
    if not late:
        check(b'fatal: new migration draft changed\n' in r.gated_stderr, ('wrong creation refusal', r.gated_stderr))
    elif not error:
        check(b'fatal: migration stage changed\n' in r.gated_stderr, ('wrong close refusal', r.gated_stderr))
    if error:
        records = list(sites(r.base/'events', r.root))
        check(hit.is_dir() and records == [('close', 1, '.git/ref_migration.#/'+leaf)]
              and b'close migrated reference' in r.gated_stderr and os.strerror(errno.EIO).encode() in r.gated_stderr,
              ('missed disputed close', records, r.gated_stderr))
    check(expected and all(generation(path) == stamp for path, stamp in expected.items()),
          ('modified disputed migration draft', leaf, action))
    # Move the retained private stage aside as its owner. Do not delete or repair disputed files.
    saved = r.base/'saved'
    stage.rename(saved)
    check(physical_tree(r.root) == initial, ('changed live repository', leaf, action))
    old = physical_tree(saved)
    completed(r, command, migration_state(r))
    check(physical_tree(saved) == old, 'retry changed retained migration image')


def check_migration_drafts(base, trace):
    for table, algo in ((False, 'sha1'), (True, 'sha256')):
        root = base/algo
        seed = Repo(root/'seed', GIT, {}, table, algorithm=algo)
        command, _ = prepare(seed, 'refs-migrate')
        preview = dry_image(Repo(root/'git-preview', GIT, {}, table, seed=seed), command)
        if FORI != GIT:
            check(dry_image(Repo(root/'native-preview', FORI, {}, table, seed=seed), command) == preview,
                  ('different dry-run image', algo))
        for tool in dict.fromkeys((GIT, FORI)):
            r = Repo(root/tool.name, tool, {}, table, seed=seed)
            if not table:
                # An old ref may already have an alias. Retiring one name changes the other's link count.
                heads = r.dot/'refs/heads'
                os.link(heads/'main', heads/'other')
            completed(r, command, migration_state(r))
        if FORI == GIT:
            print('PASS migration drafts Git only', algo)
            continue
        nested = 'logs/refs/heads/main' if table else 'reftable/tables.list'
        for i, leaf in enumerate(('HEAD', nested)):
            for action in ('edit', 'edit-error', 'link', 'replace', 'close-link', 'close-edit'):
                r = Repo(root/str(i)/action, FORI, trace, table, seed=seed)
                disputed(r, command, leaf, action, dry=action == 'replace', error=action in ('edit-error', 'close-edit'))
        print('PASS migration drafts', algo, 'creation 8 close 4 retries 12 clean 2 preview 2', flush=True)
