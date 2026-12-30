"""Publication boundaries for fresh, single-letter mail writer fixtures."""
import stat


OUTPUTS = {'mailinfo': ('message', 'patch'), 'mailsplit': ('0001',)}


def staged(writer, events):
    # The ordinary subject-only letter has an empty message, but both files
    # must still close and publish. Do not replace this fixture with a body.
    if writer not in OUTPUTS:
        return False
    direct = [('write', 1, 'out/0001'), ('close', 1, 'out/0001')]
    if writer == 'mailinfo':
        direct = [('close', 1, 'out/message'), ('write', 1, 'out/patch'), ('close', 2, 'out/patch')]
    if events == direct:
        return False
    expected = [('write', 1, 'out/tmp')]
    for i, name in enumerate(OUTPUTS[writer], 1):
        expected.extend([('close', i, 'out/tmp'), ('link', i, 'out/' + name)])
    if events != expected:
        raise RuntimeError(('unexpected mail publication inventory', writer, events))
    return True


def before_retry(root, writer, site, result):
    # A second close or link can fail after the empty message is public.
    # Inspect before retry can hide a partial output or remove evidence.
    op, n, _, _ = site
    prefix = ['message'] if writer == 'mailinfo' and op in ('close', 'link') and n == 2 else []
    out = root / 'out'
    found = sorted(p.name for p in out.iterdir())
    if result.returncode != 128 or result.stdout or found != prefix:
        raise RuntimeError(('unexpected mail failure image', site, result.returncode, result.stdout[:100], found))
    if prefix:
        stamp = (out / 'message').lstat()
        if not stat.S_ISREG(stamp.st_mode) or stamp.st_nlink != 1 or stamp.st_size:
            raise RuntimeError(('invalid published message', site))
    print('checked mail prefix', writer, site, 'message' if prefix else 'empty', flush=True)


def controls(opts, base, writer):
    """Check a real body and post-link cleanup separately from ordinary replays."""
    import io_errors
    import overlap
    import writers

    def fixture(name):
        return overlap.Repo(base / name, opts.fori, {}, False, seed=opts.io_seed)

    ref = fixture('reference')
    command, data = writers.prepare(ref, writer)
    header, separator, body = data.partition(b'\n\n')
    if not separator or not body.startswith(b'---\n'):
        raise RuntimeError('expected subject-only mail fixture')
    data = header + separator + b'Original message body.\n\n' + body
    clean = ref.run(command, data, exe=opts.upstream)
    names = OUTPUTS[writer]
    expected = {name: (ref.root / 'out' / name).read_bytes() for name in names}
    if clean.returncode or not all(expected.values()):
        raise RuntimeError(('missing Git mail output', writer, clean.returncode))

    def trial(label, site=None):
        r = fixture(label)
        out = r.root / 'out'
        out.mkdir()
        result, events = io_errors.run(opts.trace_env, r.base, r.root, overlap.argv(opts.fori, command),
                                       dict(r.env, OV_IO_UNLINK='1'), data, site, writer)
        return result, events, out

    result, events, out = trial('clean')
    if (result.returncode or result.stdout != clean.stdout
            or {p.name: p.read_bytes() for p in out.iterdir()} != expected):
        raise RuntimeError(('mail output differs from Git', writer))
    if opts.fori == opts.upstream:
        print('checked mail body Git baseline', writer)
        return
    inventory = [('write', n, 'out/tmp') for n in range(1, len(names) + 1)]
    for n, name in enumerate(names, 1):
        inventory.extend([('close', n, 'out/tmp'), ('link', n, 'out/' + name), ('unlink', n, 'out/tmp')])
    if events != inventory:
        raise RuntimeError(('wrong mail body inventory', events))
    for op, n, path in inventory:
        if op not in ('write', 'unlink'):
            continue
        for error in io_errors.ERRORS:
            site = op, n, path, error
            result, _, out = trial(f'{op}-{n}-{error}', site)
            if result.returncode != 128 or result.stdout:
                raise RuntimeError(('mail failure status or stdout', site, result.returncode, result.stdout[:100]))
            files = {p.name: p for p in out.iterdir()}
            if op == 'unlink':
                # The link is visible. Do not replay or discard either name.
                draft, = [files.pop(key) for key in list(files) if key.startswith('tmp_fori_')]
                stamp = draft.lstat()
                target = files[names[n-1]]
                if (not stat.S_ISREG(stamp.st_mode) or stamp.st_nlink != 2
                        or not draft.samefile(target) or draft.name.encode() not in result.stderr):
                    raise RuntimeError(('unverified retained mail draft', site))
            visible = names[:n] if op == 'unlink' else ()
            if (any(not stat.S_ISREG(p.lstat().st_mode) for p in files.values())
                    or {key: p.read_bytes() for key, p in files.items()} != {key: expected[key] for key in visible}):
                raise RuntimeError(('unexpected mail body prefix', site, sorted(files)))
            print('checked mail body', writer, site, flush=True)
