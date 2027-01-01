"""Paired process measurements. Run in a disposable directory, never the checkout."""

import argparse, json, os, random, resource, shutil, subprocess as sp, sys, tempfile, time
import cases
from itertools import islice
from statistics import median
from pathlib import Path

HERE = Path(__file__).resolve().parent
CONTROL = False
TINY = os.getenv("FORI_BENCH") == "tiny"
LINUX = sys.platform.startswith("linux")
SOURCES = {
    "go": ("golang/go", "6885bad7dd86880be6929c02085e5c7a67ff2887"),
    "linux": ("torvalds/linux", "ffc253263a1375a65fa6c9f62a893e9767fbebfa"),
}
# group, label, argv, fixture change, warm starts per batch
OPS = [
    ("Asked by tools", "head", "rev-parse HEAD", "", 10),
    *[
        ("Looking", "status-" + s, "status --porcelain=v2 -z", s, 1)
        for s in ("clean", "one", "hundred", "untracked")
    ],
    *[
        ("Recording", "add-" + s, "add -- bench-input", s, 1)
        for s in ("single", "thousand", "thousand-new", "large")
    ],
    ("Recording", "add-all", "add -A", "hundred", 1),
    ("Looking", "staged", "diff --cached --raw -z", "stage", 2),
    ("Recording", "commit", "commit -m record", "stage", 1),
    ("Asked by tools", "batch", "cat-file --batch", "batch", 1),
    ("Upkeep", "pack", "index-pack --stdin", "pack", 1),
    *cases.EXTRA,
]
LABELS = [op[1] for op in OPS]


def machine(candidate=None):
    if LINUX:
        model = sp.check_output(["lscpu"], text=True, env=dict(os.environ, LC_ALL="C"))
        cpu = next(
            (
                s.split(":", 1)[1].strip()
                for s in model.splitlines()
                if s.startswith("Model name:")
            ),
            os.uname().machine,
        )
    else:
        cpu = sp.check_output(
            ["sysctl", "-n", "machdep.cpu.brand_string"], text=True
        ).strip()
    host = dict(cpu=cpu, load=os.getloadavg())
    if candidate is not None:
        import hashlib

        digest = hashlib.sha256()
        with candidate.open('rb') as stream:
            for chunk in iter(lambda: stream.read(1 << 20), b''):
                digest.update(chunk)
        host['candidate_sha256'] = digest.hexdigest()
    return host


def git(*args):
    return sp.check_output([A, *args])


def files(folder, n, prefix=""):
    folder.mkdir()
    for i in range(n):
        (folder / str(i)).write_text(f"{prefix}{i}\n")


def environment(root):
    # Only this run's launcher may select the service log cleared before each arm.
    for key in ('FORI_SERVER_LOG', 'FORI_LAUNCHER', 'FORI_PACE', 'FORI_PYTHON',
                'FORI_TRACE_PACK_RANGES', 'FORI_TRACE_FETCH_WORK'):
        os.environ.pop(key, None)
    os.environ.update(
        HOME=str(root),
        PATH=str(A.parent) + os.pathsep + os.environ["PATH"],
        FORI_SERVER=str(A),
        GIT_CONFIG_NOSYSTEM="1",
        GIT_CONFIG_GLOBAL=os.devnull,
        LC_ALL="C",
        TZ="UTC",
    )
    for role in ("AUTHOR", "COMMITTER"):
        for k, v in dict(
            NAME="Test", EMAIL="test@example.org", DATE="2024-01-01T00:00:00Z"
        ).items():
            os.environ[f"GIT_{role}_{k}"] = v


def clone_checkout(upstream, source, root, *, no_local=False):
    # An inherited index, config or object directory must not escape the clone.
    for key in tuple(os.environ):
        if key.startswith(('GIT_', 'FORI_')):
            del os.environ[key]
    global A
    A = upstream
    environment(root)
    repo = root / 'repo'
    sharing = ['--no-local'] if no_local else ['--no-hardlinks', '--dissociate']
    git('clone', '--quiet', *sharing, '--', source, repo)
    git('-C', repo, 'config', 'maintenance.auto', 'false')
    git('-C', repo, 'config', 'gc.auto', '0')
    return repo


def child_milliseconds(start, before):
    wall = (time.perf_counter_ns() - start) / 1e6
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    return wall, 1000 * (after.ru_utime - before.ru_utime), 1000 * (after.ru_stime - before.ru_stime)


def rooted_history(store, tip, length):
    # A depth-limited fetch alone is still shallow. Keep the actual sequence
    # of first-parent trees, but give the oldest one a genuine root commit.
    trees = git(
        "-C", store, "log", "--first-parent", f"-{length}", "--format=%T", tip
    ).splitlines()
    if len(trees) != length:
        raise ValueError(f"expected {length} source trees, got {len(trees)}")
    parents = []
    for i, tree in enumerate(reversed(trees)):
        commit = git(
            "-C", store, "commit-tree", tree, *parents, "-m", f"snapshot {i}"
        ).strip()
        parents = ["-p", commit]
    git("-C", store, "update-ref", "refs/heads/main", commit)
    git("-C", store, "repack", "-ad")
    return commit


def convert_snapshot(store, rooted):
    # Rebuild IDs from the pinned SHA-1 history, not a synthetic size proxy.
    with sp.Popen([A, '-C', store, 'fast-export', 'refs/heads/main'], stdout=sp.PIPE) as export:
        sp.run([A, 'fast-import', '--quiet'], stdin=export.stdout, check=True)
    if export.returncode:
        raise ValueError('snapshot export failed')
    listing = ['ls-tree', '-rz', '--format=%(objectmode) %(path)']
    if git(*listing, 'HEAD') != git('-C', store, *listing, 'refs/heads/main'):
        raise ValueError('changed snapshot paths or modes')
    if not rooted:
        Path('.git/shallow').write_bytes(git('rev-parse', 'HEAD'))
    git('repack', '-ad')
    return 'HEAD'


def fixture(name, root, cache=None):
    repo = root / name
    repo.mkdir()
    os.chdir(repo)
    git("init", "-q", "-b", "main")
    git("config", "gc.auto", "0")
    git("config", "maintenance.auto", "false")
    if TINY or name in ("small", "middle"):
        files(Path("src"), 110 if TINY else 1200 if name == "small" else 12000)
        git("add", ".")
        git("commit", "-qm", "base")
        if name == "go-200":
            for i in range(3):
                Path("src/0").write_text(f"snapshot {i}\n")
                git("commit", "-qam", str(i))
            rooted_history(repo, "HEAD", 4)
        git("repack", "-ad")
    else:
        rooted = name == "go-200"
        project, oid = SOURCES["go" if rooted else name]
        store = cache / (oid + "-200" if rooted else oid)
        if not store.exists():
            store.mkdir(parents=True)
            git("-C", store, "init", "-q", "--bare", "--object-format=sha1", "--ref-format=files")
            git(
                "-C",
                store,
                "fetch",
                "--quiet",
                "--depth=200" if rooted else "--depth=1",
                "--no-tags",
                "https://github.com/" + project,
                oid,
            )
            if rooted:
                rooted_history(store, oid, 200)
            else:
                git("-C", store, "update-ref", "refs/heads/main", oid)
                git("-C", store, "repack", "-ad")
        if git('rev-parse', '--show-object-format').strip() == b'sha256':
            oid = convert_snapshot(store, rooted)
        else:
            # Reuse the exact pack, without alternates or a network remote.
            for p in (store / "objects/pack").glob("pack-*"):
                shutil.copyfile(p, Path(".git/objects/pack") / p.name)
            if rooted:
                oid = git("-C", store, "rev-parse", "refs/heads/main").strip()
            else:
                shutil.copyfile(store / "shallow", ".git/shallow")
        git("reset", "-q", "--hard", oid)
        if rooted:
            if git("rev-list", "--count", "HEAD").strip() != b"200":
                raise ValueError("incomplete Go clone source")
            git("fsck", "--connectivity-only", "--no-dangling")
    return repo


def tracked_paths():
    paths = (Path(os.fsdecode(p)) for p in git("ls-files", "-z").split(b"\0") if p)
    return list(islice((p for p in paths if not p.is_symlink() and p.is_file()), 100))


def prepare(change, root, tracked):
    path = Path("bench-input")
    if change in ("one", "hundred"):
        for p in tracked[: 1 if change == "one" else 100]:
            with p.open("ab") as f:
                f.write(b"change\n")
    if change in ("single", "stage", "large"):
        path.write_bytes(b"x" * (10 if TINY or change != "large" else 32 << 20))
    if change in ("untracked", "thousand", "thousand-new"):
        if change == "untracked":
            for i in range(2 if TINY else 100):
                files(Path(f"untracked-{i}"), 5 if TINY else 100)
        else:
            # Plain numbers already exist in the synthetic fixture's pack.
            prefix = "bench-new-" if change == "thousand-new" else ""
            files(path, 10 if TINY else 1000, prefix)
    if change == "stage":
        git("add", "bench-input")
    if change == "batch":
        ids = git("ls-files", "-s", "-z").split(b"\0")[:5000]
        data = root / "ids"
        data.write_bytes(b"".join(x.split()[1] + b"\n" for x in ids if x))
        return data
    if change == "pack":
        pack = next(Path(".git/objects/pack").glob("*.pack")).absolute()
        (root / "receive").mkdir(exist_ok=True)
        os.chdir(root / "receive")
        git("init", "-q")
        return pack
    return Path(os.devnull)


def snapshot(root, ref):
    # Keep immutable pack files linked. Reset loose objects, refs, logs and index together.
    base = root / ref

    def copy(src, dst):
        if "/objects/pack/" in src:
            return os.link(src, dst)
        return shutil.copy2(src, dst)

    shutil.rmtree(base, ignore_errors=True)
    shutil.copytree(".git", base, copy_function=copy)

    def restore():
        shutil.rmtree(".git")
        shutil.copytree(base, ".git", copy_function=copy)

    return restore


def prime_cache(root, binary, args, expected, save=None, name='untrackedCache'):
    # Git can invalidate every cached directory if its mtime shares the index second.
    time.sleep(1.05)
    rows = {}
    restore = None
    for step in ('prime', 'reuse'):
        events = root / step
        events.unlink(missing_ok=True)
        env = dict(os.environ, GIT_TRACE2_EVENT=str(events), GIT_TRACE2_EVENT_NESTING='20')
        if sp.check_output([binary, *args], env=env) != expected or b'UNTR' not in Path('.git/index').read_bytes():
            raise RuntimeError('untracked output or cache differs')
        rows[step] = {e['key']: e['value'] for e in map(json.loads, events.read_text().splitlines())
                      if e.get('category') == 'read_directory' and 'key' in e}
        if step == 'prime' and save:
            restore = save(name)
            restore()
    if int(rows['reuse']['opendir']) >= int(rows['prime']['opendir']):
        raise RuntimeError(f'no reuse: {rows}')
    return rows, restore


def watcher(root):
    # Never replace the daemon's live socket or its watched directory.
    monitor = ('-c', 'core.fsmonitor=true')
    git(*monitor, 'fsmonitor--daemon', 'start')
    git(*monitor, 'status', '--porcelain=v2', '-z')
    git(*monitor, 'fsmonitor--daemon', 'status')
    if b'FSMN' not in Path('.git/index').read_bytes():
        raise ValueError('watcher did not prime the index')
    shutil.copy2('.git/index', root / 'watched')

    def reset(index):
        def restore():
            shutil.copy2(index, '.git/index')
            shutil.rmtree('.git/objects')
            shutil.copytree(root / 'plain/objects', '.git/objects', copy_function=lambda s, d:
                            os.link(s, d) if '/objects/pack/' in s else shutil.copy2(s, d))
        return restore

    return reset(root / 'watched'), reset(root / 'settled/index')


def workloads(repo, root, selected):
    tracked = tracked_paths()
    made_history = False
    for group, label, argv, change, count in sorted(
        OPS, key=lambda op: op[3] == "history"
    ):
        if selected and label not in selected:
            continue
        os.chdir(repo)
        git("reset", "--hard", "-q", "HEAD")
        git("clean", "-qfdx")
        if change == "history" and not made_history and repo.name != "go-200":
            cases.history(git, TINY)
            made_history = True
        data = prepare(change, root, tracked)
        words = argv.split()
        with cases.setup(git, label, change, tracked, root, words) as (
            reset,
            directory,
        ):

            def command(binary):
                return cases.command(binary, words, label, directory)

            def save(ref):
                restore = snapshot(root, ref)

                def rewind():
                    restore()
                    reset()

                return rewind

            yield group, label, count, data, command, save


def arm_control(host, exe):
    source = os.getenv('FORI_ARM_SAMPLE')
    if source is None:
        return
    import hashlib
    import platform
    if (source not in ('hosted', 'pool') or not LINUX or platform.machine() != 'aarch64'
            or not host['cpu'].strip() or host['cpu'] in ('unknown', 'aarch64')):
        raise ValueError('expected a known Linux ARM sample source and CPU')
    with A.open('rb') as stream:
        digest = hashlib.file_digest(stream, 'sha256').hexdigest()
    # Exercise the same launcher and Git binary, outside all scored pairs.
    def start():
        return measure(exe, [A, '--version'], Path(os.devnull), 1, False)['wall_ns']
    start()
    pairs = []
    for i in range(20):
        pair = [start(), start()]
        pairs.append(pair[::-1] if i % 2 else pair)
    host['arm_sample'] = dict(source=source, cores=len(os.sched_getaffinity(0)), git_sha256=digest,
                              version_ns=pairs)


def launcher(root):
    exe = root / "run"
    sp.run(["cc", "-O2", HERE / "run.c", "-o", exe], check=True)
    return exe


class Failed(Exception):
    pass


def measure(exe, cmd, data, count, cold, *, faults=False, server=None, keep_starts=False):
    starts = [] if keep_starts else None
    wall = cpu = peak = minor = major = 0
    system = blocks = voluntary = involuntary = 0
    with data.open("rb") as f:
        if cold:
            os.sync()
            sp.run(
                ["sudo", "-n", "tee", "/proc/sys/vm/drop_caches"],
                input=b"3\n",
                stdout=sp.DEVNULL,
                check=True,
            )
        for _ in range(count):
            f.seek(0)
            p = sp.run([exe, *cmd], stdin=f, capture_output=True, check=True)
            (status, elapsed, used, rss, soft, hard, kernel, inputs,
             voluntary_cs, involuntary_cs, start) = p.stdout.split()
            if int(status):
                raise Failed(f'exit {int(status)}: {p.stderr.decode(errors="replace")}')
            if starts is not None:
                starts.append((elapsed, used, rss, soft, hard, kernel, inputs, voluntary_cs, involuntary_cs))
            wall += int(elapsed)
            cpu += float(used)
            peak = max(peak, int(rss))
            if faults:
                minor += int(soft)
                major += int(hard)
                system += float(kernel)
                blocks += int(inputs)
                voluntary += int(voluntary_cs)
                involuntary += int(involuntary_cs)
    row = dict(wall_ns=wall / count, cpu_s=cpu / count, rss_bytes=peak)
    if starts is not None:
        row['count_starts'] = [
            dict(wall_ns=int(elapsed), cpu_s=float(used), rss_bytes=int(rss), minor_faults=int(soft),
                 major_faults=int(hard), system_cpu_s=float(kernel), input_blocks=int(inputs),
                 voluntary_switches=int(voluntary_cs), involuntary_switches=int(involuntary_cs))
            for elapsed, used, rss, soft, hard, kernel, inputs, voluntary_cs, involuntary_cs in starts
        ]
    if server and server.exists():
        calls = [tuple(map(int, line.split())) for line in server.read_text().splitlines()]
        if count != 1 or not calls:
            raise Failed('expected one command with service observations')
        row.update(server_ns=sum(t for t, _, _ in calls), server_rss_bytes=max(m for _, m, _ in calls),
                   server_calls=len(calls))
        # Only one nested service partitions the command into three disjoint intervals.
        if len(calls) == 1:
            duration, _, service_start = calls[0]
            before = service_start - int(start)
            after = wall - before - duration
            if duration <= 0 or min(before, after) < 0:
                raise Failed('service outside command interval')
            row.update(before_server_ns=before, after_server_ns=after)
    if faults:
        row.update(minor_faults=minor / count, major_faults=major / count,
                   system_cpu_s=system / count, input_blocks=blocks / count,
                   voluntary_switches=voluntary / count, involuntary_switches=involuntary / count)
    return row


def pack_members(result):
    # Different compression and delta choices are legal. Verify each pack and
    # compare the objects in it, not its compressed representation.
    with tempfile.TemporaryDirectory() as tmp:
        # Read back without access to the original bases. This is outside
        # the timed pairs, including the chain-depth and integrity checks.
        fmt = git("rev-parse", "--show-object-format").strip().decode()
        git("init", "-q", "--bare", "--object-format=" + fmt, tmp)
        command = [A, "-C", tmp]
        checked = sp.run(
            [*command, "index-pack", "--strict", "--stdin"],
            input=result.stdout,
            capture_output=True,
        )
        if checked.returncode:
            return checked
        checksum = checked.stdout.split()[-1].decode()
        idx = f"objects/pack/pack-{checksum}.idx"
        verified = sp.run([*command, "verify-pack", "-v", idx], capture_output=True)
        if verified.returncode:
            return verified
        for line in verified.stdout.splitlines():
            fields = line.split()
            if (
                len(fields) == 7
                and len(fields[0]) == len(checksum)
                and int(fields[5]) > 50
            ):
                return sp.CompletedProcess(
                    command, 1, b"", b"pack exceeds default depth"
                )
        fsck = sp.run(
            [*command, "fsck", "--strict", "--full", "--no-dangling"],
            capture_output=True,
        )
        if fsck.returncode:
            return fsck
        with (Path(tmp) / idx).open("rb") as index:
            rows = sp.check_output([*command, "show-index"], stdin=index).splitlines()
        result.stdout = b"".join(row.split()[1] + b"\n" for row in rows)
        return result


FETCH_PHASES = {
    'odb': ('verify_received', 'install_loose', 'install_pack'),
    'fetch': ('negative_trees', 'walk_objects', 'boundary_lookup', 'boundary_sort', 'boundary_parse', 'boundary_retry'),
}


WALK_FIELDS = ('walk_header_ns', 'walk_body_ns', 'walk_links_ns', 'walk_trees', 'walk_tree_bytes')
TREE_FIELDS = ('tree_count', 'tree_bytes', 'tree_compressed', 'tree_decode_ns', 'tree_hash_ns', 'tree_output_ns')
WITNESS_FIELDS = ('walk_seed_trees', 'walk_negative_edges', 'walk_inherited_trees')
STREAM_TYPES = ('stored', 'fixed', 'dynamic', 'multi', 'split')
STREAM_METRICS = ('count', 'bytes', 'compressed', 'decode_ns')
STREAM_FIELDS = tuple(f'tree_{kind}_{metric}' for kind in STREAM_TYPES for metric in STREAM_METRICS)
REFILL_FIELDS = ('tree_refilled', 'tree_refill_calls', 'tree_refill_bytes', 'tree_refill_ns')
WORK_FIELDS = (*WALK_FIELDS, *TREE_FIELDS, *WITNESS_FIELDS, *STREAM_FIELDS, *REFILL_FIELDS)
RANGE_FIELDS = ('range_sum_ns', 'range_max_ns', 'range_scope_ns', 'range_resolve_ns')
INTERVAL_FIELDS = ('range_start_ns', 'range_stop_ns', 'range_bytes', 'range_prefixes')
PARSE_FIELDS = ('ordered_read_ns', 'prefix_ns', 'prefix_read_ns', 'prefix_count', 'prefix_compressed', *RANGE_FIELDS)
SCAN_FIELDS = ('targets', 'bases', 'backward', 'forward', 'split', 'ofs', 'ref', 'prefixes')
OFS_FIELDS = ('ofs_adjacent', 'ofs_near', 'ofs_far', 'ofs_missing')


def fetch_visits(events, boundary=None, ranges=None):
    # The server and its helpers may append events before the client flushes.
    root = None
    phases = []
    active = None
    interval = 0
    visits = []
    exited = False
    for line in events:
        event = json.loads(line)
        sid = event['sid']
        if '/' in sid:
            continue
        if event['event'] == 'cmd_name' and event['name'] == 'fetch':
            if root is not None:
                raise ValueError('multiple fetch clients in trace')
            root = sid
        if root is None or sid != root:
            continue
        category, label = event.get('category'), event.get('label')
        if event.get('thread') == 'main' and label in FETCH_PHASES.get(category, ()):
            if event['event'] == 'region_enter':
                if active is not None:
                    raise ValueError('overlapping fetch phases')
                active = label
            elif event['event'] == 'region_leave':
                seconds = event.get('t_rel')
                if (interval or active != label or type(seconds) not in (float, int)
                        or not 0 <= seconds < float('inf')):
                    raise ValueError('invalid fetch phase')
                phases.append([label, round(seconds * 1e6)])
                active = None
        if (ranges is not None and event['event'] == 'data' and category == 'odb'
                and event.get('thread') == 'main' and active in ('walk_objects', 'boundary_parse')
                and event.get('key') in ('boundary_pack', 'pack_window', 'pack_ordered')):
            ranges.append((active, event['key'], event['value']))
        if (ranges is not None and boundary is not None and event['event'] == 'data' and category == 'odb'
                and event.get('thread') == 'main' and active == 'boundary_parse' and event.get('key', '').startswith('scan_')):
            key = event['key'][5:]
            sources = boundary.setdefault('scan_sources', {})
            if key not in (*SCAN_FIELDS, *OFS_FIELDS) or key in sources or not str(event['value']).isdecimal():
                raise ValueError('invalid boundary scan counter')
            sources[key] = int(event['value'])
        if (ranges is not None and boundary is not None and event['event'] == 'data' and category == 'odb'
                and event.get('thread') == 'main' and active == 'walk_objects' and event.get('key') == 'buffered_tree_bytes'):
            size = event['value']
            if not str(size).isdecimal() or int(size) > 32 << 20:
                raise ValueError('invalid buffered tree size')
            boundary.setdefault('buffered_tree_bytes', []).append(int(size))
        if event['event'] == 'data' and category == 'odb' and event.get('key') == 'collision_index_bytes':
            value = event['value']
            if not str(value).isdecimal() or not 65536 < int(value) <= 1048576:
                raise ValueError('invalid collision index length')
            if boundary is not None:
                boundary.setdefault('collision_index_bytes', []).append(int(value))
        if event['event'] == 'data' and category == 'fetch':
            key = event.get('key')
            parse = key in (*PARSE_FIELDS, *INTERVAL_FIELDS, 'boundary_workers')
            if (parse or key in WORK_FIELDS) and event.get('thread') != 'main':
                continue
            if parse and active != 'boundary_parse':
                raise ValueError('prefix work outside boundary parse')
            if key in INTERVAL_FIELDS:
                # A dropped and a duplicated column could otherwise silently
                # associate one range's work with a different range's clock.
                if key != INTERVAL_FIELDS[interval]:
                    raise ValueError('invalid boundary range event order')
                interval = (interval + 1) % len(INTERVAL_FIELDS)
            if parse or key in (*WORK_FIELDS, 'closure_objects', 'closure_reused_lookups',
                                'boundary_blob_edges', 'boundary_headers', 'boundary_scan_reads',
                                'boundary_scan_bytes', 'boundary_direct_rows', 'boundary_direct_hits'):
                value = event['value']
                if not str(value).isdecimal():
                    raise ValueError(f'invalid {key} count')
                if key == 'closure_objects':
                    visits.append(int(value))
                elif boundary is not None:
                    boundary.setdefault(key, []).append(int(value))
        if event['event'] == 'exit' and event['code'] == 0:
            exited = True
    if not exited:
        raise ValueError('missing successful fetch client trace')
    if active is not None:
        raise ValueError('unfinished fetch phase')
    if phases and boundary is not None:
        boundary['fetch_phases_us'] = phases
    return visits


def fetch_probe(cmd, stream, root, row, *, ranges=None, **extra):
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        trace = Path(tmp).resolve() / 'events'
        env = dict(os.environ, GIT_TRACE2_EVENT=str(trace), GIT_TRACE2_EVENT_NESTING='20', **extra)
        env.pop('GIT_TRACE2_PARENT_SID', None)
        if ranges is not None:
            env['FORI_TRACE_PACK_RANGES'] = '1'
        result = sp.run(cmd, stdin=stream, capture_output=True, env=env)
        if not result.returncode:
            with trace.open('rb') as events:
                row['closure_objects'] = fetch_visits(events, row, ranges)
        return result


def run(row, commands, data, restore, args, *, faults=False):
    outputs = []
    edits = []
    for cmd, reset in zip(commands, restore):
        reset()
        with data.open("rb") as f:
            result = sp.run(cmd, stdin=f, capture_output=True)
            if not result.returncode and "/pack-objects/" in row["name"]:
                row.setdefault("pack_bytes", []).append(len(result.stdout))
                result = pack_members(result)
            if (
                not result.returncode
                and row["name"].startswith("go-200/clone-")
                and not row["name"].startswith("go-200/clone-ssh-depth/")
            ):
                # A quiet clone prints nothing even if it loses history. Verify
                # the complete checkout before starting any timed pairs.
                actual = sp.run(
                    [A, "--no-lazy-fetch", "-C", "checkout", "rev-list", "--count", "HEAD"],
                    capture_output=True,
                )
                if (
                    actual.returncode
                    or actual.stdout.strip() != (b"4" if TINY else b"200")
                    or Path("checkout/.git/shallow").exists()
                ):
                    row.update(state="invalid", error=f"incomplete clone: {actual!r}")
                    return
            if not result.returncode and "/push-" in row["name"]:
                try:
                    cases.verify_push(A, row["name"])
                except (sp.CalledProcessError, ValueError) as error:
                    row.update(state="invalid", error=f"incomplete push: {error}")
                    return
            if not result.returncode and "/" in row["name"]:
                try:
                    label = row['name'].split('/')[1]
                    if row['name'].startswith('many/'):
                        import many_files
                        edits.append(many_files.check(label, git))
                    else:
                        edits.append(cases.check_edit(git, label, cmd))
                except (OSError, sp.CalledProcessError, ValueError) as error:
                    row.update(state="invalid", error=f"incorrect edit: {error}")
                    return
            outputs.append(result)
    if len(edits) == 2 and edits[0] != edits[1]:
        row.update(state="invalid", error=f"different resulting objects: {edits!r}")
        return
    a, b = outputs
    if a.returncode or b.returncode or a.stdout != b.stdout:
        row["state"] = (
            "not supported"
            if b.returncode and b"not supported by fori yet" in b.stderr
            else "invalid"
        )
        diff = ""
        if a.stdout != b.stdout:
            i = next(
                (i for i, (x, y) in enumerate(zip(a.stdout, b.stdout)) if x != y),
                min(len(a.stdout), len(b.stdout)),
            )
            diff = f" stdout byte {i}: {a.stdout[i:i+24]!r} vs {b.stdout[i:i+24]!r};"
        row["stderr"] = [p.stderr.decode(errors="replace") for p in outputs]
        row["statuses"] = [p.returncode for p in outputs]
        row["error"] = (
            f"exit {a.returncode}/{b.returncode};{diff} stderr: "
            + " / ".join(s[:240] for s in row["stderr"])
        )
        return
    pairs = row["pairs"] = []
    # JSON object member order is not a durable record of execution order.
    fetch = '/fetch-ssh-little/' in row['name'] and row['starts'] == 1 and not row['cold']
    keep_starts = '/rev-list-count/' in row['name'] and row['starts'] == 2 and not row['cold']
    order = [] if fetch or keep_starts else None
    if order is not None:
        row['fetch_first' if fetch else 'count_first'] = order
    for i in range(args.pairs):
        if i % 2 == 0:
            first = random.randrange(2)
        else:
            first = 1 - first
        pair = {}
        for j in (first, 1 - first):
            restore[j]()
            try:
                server = os.getenv('FORI_SERVER_LOG') if row.get('group') == 'Network' else None
                if server:
                    server = Path(server)
                    server.unlink(missing_ok=True)
                sample = measure(args.exe, commands[j], data, row['starts'], row['cold'],
                                 faults=faults or fetch, server=server, keep_starts=keep_starts)
                if server and 'server_ns' not in sample:
                    if j == 1 and row['name'].startswith(('small/clone-local/', 'go-200/clone-local/')):
                        sample.update(server_ns=0, server_rss_bytes=0, server_calls=0)
                    else:
                        row.update(state='invalid', error='missing server observation')
                        return
                pair['ab'[j]] = sample
            except Failed as e:
                row.update(state='invalid', error=f'pair {i+1}, {"ab"[j]} {e}')
                return
        pairs.append(pair)
        if order is not None:
            order.append('ab'[first])
    # Repeat the same snapshot after all native pairs. Never trace a timing or its output control.
    if commands[1][1:] == ['fetch', 'origin'] and os.getenv('FORI_SERVER_LOG'):
        restore[1]()
        try:
            with data.open('rb') as stream:
                probe = fetch_probe(commands[1], stream, args.exe.parent, row)
            if probe.returncode or probe.stdout != b.stdout:
                raise ValueError(f'output or exit differs (exit {probe.returncode})')
            cases.check_edit(git, row['name'].split('/')[1], commands[1])
        except (OSError, sp.CalledProcessError, ValueError, KeyError) as error:
            row.update(state='invalid', error=f'fetch closure probe: {error}')
            return
    if '/push-' in row['name'] and os.getenv('FORI_SERVER_LOG'):
        import push_wire

        label = row['name'].split('/')[1]
        recordings = {}
        for side, cmd, reset in zip('ab', commands, restore):
            reset()
            try:
                _, recordings[side] = push_wire.capture(cmd, args.exe.parent, A, label)
                cases.verify_push(A, row['name'])
            except (OSError, sp.SubprocessError, ValueError) as error:
                row.update(state='invalid', error=f'push wire probe {side}: {error}')
                return
        row['push_wire'] = recordings
    row["ratio"] = median(p["a"]["wall_ns"] / p["b"]["wall_ns"] for p in pairs)


def reference(ref):
    algo = os.getenv('GIT_DEFAULT_HASH', 'sha1')
    refs = os.getenv('GIT_DEFAULT_REF_FORMAT', 'files')
    return ref if (algo, refs) == ('sha1', 'files') else f'{algo}-{refs}-{ref}'


def main():
    global A
    parser = argparse.ArgumentParser()
    for key in ("a", "b", "json"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument("--pairs", type=int, default=2 if TINY else 20)
    parser.add_argument("--cache", type=Path, default=Path.home() / ".cache/fori-packs")
    parser.add_argument("--cold", action="store_true")
    parser.add_argument('--plain', action='store_true', help='plain reference only')
    parser.add_argument('--design', action='store_true')
    parser.add_argument('--paced', action='store_true')
    parser.add_argument("--ops", nargs="+", choices=LABELS)
    parser.add_argument("--sizes", nargs="+", choices=["small", *SOURCES, "go-200", "many"])
    args = parser.parse_args()
    if args.paced and (not args.design or not args.ops or any('-ssh' not in op for op in args.ops)):
        parser.error('paced panels require explicit DESIGN loopback operations')
    if args.pairs < (1 if TINY else 20):
        parser.error("need 20 pairs")
    A = args.a.absolute()
    B = args.b.absolute()
    output = args.json.absolute()
    cache = args.cache.absolute()
    sizes = args.sizes or (["small"] if TINY else ["small", *SOURCES, "go-200"])
    if (
        sizes == ["go-200"]
        and args.ops
        and any(not x.startswith("clone-") for x in args.ops)
    ):
        parser.error("go-200 is a clone-only fixture")
    host = machine(B)
    rows = []
    original = Path.cwd()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        args.exe = launcher(root)
        os.environ.pop('GIT_OPTIONAL_LOCKS', None)
        environment(root)
        arm_control(host, args.exe)
        if args.design:
            os.environ.update(FORI_LAUNCHER=str(args.exe), FORI_SERVER_LOG=str(root / 'server'))
            if args.paced:
                os.environ.update(FORI_PYTHON=sys.executable, FORI_PACE=str(HERE / 'pace.py'))
        for size in sizes:
            if size == 'many':
                import many_files
                for label, words, reset in many_files.fixture(root, git, snapshot, TINY):
                    ref = reference('plain')
                    row = dict(name=f'many/{label}/{ref}', reference=ref, host=host,
                               group='Many files', cold=False, starts=1, state='ok')
                    run(row, [[p, *words] for p in (A, B)], Path(os.devnull), (reset, reset), args)
                    rows.append(row)
                    output.write_text(json.dumps(rows))
                continue
            selected = args.ops or LABELS
            if size == "go-200":
                selected = [label for label in selected if label.startswith("clone-")]
                if not selected:
                    continue
            repo = fixture(size, root, cache)
            if not TINY and not args.ops:
                skip = {"pack"} if size == "small" else {"add-thousand-new", *cases.PARALLEL}
                if size in SOURCES:
                    skip.update(cases.LIMITED_CLONES)
                selected = [label for label in selected if label not in skip]
            for group, label, count, data, command, save in workloads(
                repo, root, selected
            ):
                storage = (
                    os.getenv("GIT_DEFAULT_HASH", "sha1"),
                    os.getenv("GIT_DEFAULT_REF_FORMAT", "files"),
                )
                actual = git("rev-parse", "--show-object-format", "--show-ref-format")
                if actual.decode().split() != list(storage):
                    raise ValueError(f"{label}: expected {storage}, got {actual!r}")
                cacheable = label in (
                    "status-clean",
                    "status-one",
                    "status-hundred",
                    "status-untracked",
                    "add-all",
                )
                for ref in (
                    (['plain', 'untrackedCache', 'watcher'] if args.design else ['plain', 'untrackedCache'])
                    if cacheable and not CONTROL and not args.plain
                    else ["plain"]
                ):
                    commands = [command(p) for p in (A, B)]
                    if ref == 'untrackedCache':
                        # Each client primes and reuses its own cache, from the same settled index.
                        time.sleep(1.05)
                        git('update-index', '--force-write-index')
                        settled = save('settled')
                        status = ['status', '--porcelain=v2', '-z']
                        expected = git('--no-optional-locks', *status)
                        git('config', 'core.untrackedCache', 'true')
                        cache_probe, restore = prime_cache(root, A, status, expected, save)
                        settled()
                        git('config', 'core.untrackedCache', 'true')
                        own_probe, own = prime_cache(root, B, status, expected, save, 'ownCache')
                        restores = (restore, own)
                    elif ref == 'watcher':
                        restores = watcher(root)
                        commands[0][1:1] = ['-c', 'core.fsmonitor=true']
                    else:
                        plain = save(ref)
                        restores = (plain, plain)
                    compare_cold = LINUX and args.cold and ref != 'watcher' and label in ("head", "status-clean")
                    for cold in ([False, True] if compare_cold else [False]):
                        key = reference('paced' if args.paced else ref)
                        name = f"{size}/{label}/{key}" + ("/cold" if cold else "")
                        print(f"measuring {name}", file=sys.stderr, flush=True)
                        row = dict(
                            host=host,
                            name=name,
                            group=group,
                            reference=key,
                            cold=cold,
                            starts=1 if TINY or cold else count,
                            state="ok",
                        )
                        if ref == 'untrackedCache':
                            row.update(cache_probe=cache_probe, own_cache_probe=own_probe)
                        try:
                            run(row, commands, data, restores, args, faults=compare_cold)
                        finally:
                            if ref == 'watcher':
                                git('-c', 'core.fsmonitor=true', 'fsmonitor--daemon', 'stop')
                        plain()
                        if label == 'status-clean' and ref == 'plain' and not cold:
                            import status_age

                            row['index_age'] = status_age.observe(status_age.entries(git))
                        rows.append(row)
                        output.write_text(json.dumps(rows))

        os.chdir(original)


if __name__ == "__main__":
    main()
