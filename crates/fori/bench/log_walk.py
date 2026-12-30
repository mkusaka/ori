"""Profile dense and sparse linear log walks. Only --check is for local use."""

import argparse, contextlib, json, os, subprocess as sp, tempfile
from pathlib import Path

import bench, count, delta_headers, file_trace


def fixture(length):
    bench.git("init", "-q", "-b", "main", "--object-format=sha1")
    with sp.Popen([bench.A, "fast-import", "--quiet"], stdin=sp.PIPE) as proc:
        for i in range(length):
            # Each root differs; the rare path changes once per hundred commits.
            body = f"{i:08}"
            entry = f"M 100644 inline dense\ndata 8\n{body}\n"
            if i % 100 == 0:
                entry += f"M 100644 inline rare\ndata 8\n{body}\n"
            proc.stdin.write((f"commit refs/heads/main\ncommitter A <a@b> {1700000000+i} +0000\n"
                              f"data 8\n{body}\n{entry}\n").encode())
        proc.stdin.close()
        if proc.wait():
            raise RuntimeError("fast-import failed")
    if int(bench.git("rev-list", "--count", "HEAD")) != length:
        raise RuntimeError("incomplete history")


def shallow(padding):
    # One snapshot and a separate incremental pack, as in cases.history.
    git = bench.git
    git('init', '-q', '-b', 'main', '--object-format=sha1')
    git('config', 'gc.auto', '0')
    git('config', 'pack.threads', '1')

    def commit(i):
        return f'commit refs/heads/main\ncommitter A <a@b> {1700000000+i} +0000\ndata 6\nx{i:05}\n'

    def entry(path, text):
        return f'M 100644 inline {path}\ndata {len(text)}\n{text}\n'

    def load(data):
        sp.run([bench.A, 'fast-import', '--quiet'], input=data.encode(), check=True)
        git('repack', '-dq')

    load(commit(0) + ''.join(entry(f'd{i%16}/{i}', str(i)) for i in range(2500)) + '\n')
    parent = git('rev-parse', 'HEAD').decode().strip()
    Path('.git/shallow').write_text(parent + '\n')
    parts = []
    for i in range(1, 129):
        parts.append(commit(i))
        if i == 1:
            parts.append(f'from {parent}\n')
        if i == 105:
            parts.extend(entry(f'bulk/{j}', f'f{j}') for j in range(padding))
        parts.append(entry('bench-history', f'needle-{i}') + '\n')
    load(''.join(parts))
    git('reset', '-q', '--mixed')
    Path('.mailmap').write_text('Actual <a@b>\n' + 'Unrelated <z@b>\n' * 64)
    sizes = sorted(p.stat().st_size for p in Path('.git/objects/pack').glob('*.idx'))
    if len(sizes) != 2 or sizes[1] <= 65536 or (sizes[0] <= 65536) != (padding == 512):
        raise RuntimeError(f'unexpected shallow indexes: {sizes}')
    if git('rev-list', '--count', 'HEAD') != b'129\n':
        raise RuntimeError('incomplete shallow history')


def inflation(name, argv, binary, root, side):
    def read(args):
        return count.inflated([binary, *args], Path(os.devnull), lambda: None, root, side)

    row = read(argv)
    if 'bytes_inflated' in row:
        return row
    # Graph-only walks can avoid every inflation. Require a positive body
    # control from the same binary before interpreting a missing counter.
    if name.startswith(('graph-', 'bloom-')) and (
            argv == ['log', '--format=%H'] or argv[:2] == ['rev-list', '--count']):
        observed = read(['log', '-1']).get('bytes_inflated')
        if observed:
            return dict(bytes_inflated=0, control_bytes_inflated=observed)
    raise RuntimeError(f'missing inflate counter: {name}')


def probe(prefix, cmd, inflate, root, length, path, side):
    trace = root / "trace"
    events = root / "events"
    events.unlink(missing_ok=True)
    sp.run(cmd, env=dict(os.environ, GIT_TRACE2_EVENT=str(events)), stdout=sp.DEVNULL, check=True)
    bloom = {}
    for line in events.read_text().splitlines():
        event = json.loads(line)
        if event.get("category") == "bloom" and event.get("key") == "statistics":
            bloom = event["value"]
    if prefix.name.startswith("bloom-rare-") and not bloom.get("definitely_not"):
        raise RuntimeError(f"no Bloom negatives: {prefix.name}")
    sp.run(["strace", "-f", "-e", "trace=read,readv,pread64,write,writev", "-o", trace, *cmd],
           stdout=sp.DEVNULL, check=True)
    with trace.open() as lines:
        row = count.trace(lines)
    calls = row["syscalls"]
    row["reads_per_commit"] = sum(calls.get(k, 0) for k in ("read", "readv", "pread64")) / length
    row["bloom"] = bloom
    # One first-parent comparison per commit (root vs empty), except definite negatives.
    row["comparisons_per_commit"] = (length - bloom.get("definitely_not", 0)) / length if path else 0
    row.update(inflation(prefix.name, cmd[1:], inflate, root, side))
    prefix.with_suffix(".json").write_text(json.dumps(row, indent=2))
    print(prefix.name, row, flush=True)
    if not prefix.name.startswith('shallow-'):
        file_trace.profile(prefix, cmd, 1)
        prefix.with_suffix(".data").unlink()


def display(root, out, binary, counter, check):
    data = root / "ids"
    data.write_bytes(bench.git("rev-list", "-1001", "--objects", "--no-object-names", "HEAD"))
    launcher = None if check else bench.launcher(root)
    for name, args in [("patch", ["log", "-1001", "-p"]), ("show", ["show"]), ("batch", ["cat-file", "--batch"]),
                       ("headers", ["cat-file", "--batch-check"])]:
        source = Path(os.devnull) if name in ('patch', 'show') else data
        for side, exe in [("git", bench.A), ("fori", binary)]:
            cmd = [exe, *args]
            with source.open("rb") as stream:
                result = sp.check_output(cmd, stdin=stream)
            if side == "git":
                expected = result
            elif expected != result:
                raise RuntimeError(f"{name} output differs")
            if check:
                continue
            prefix = out / f"display-{name}-{side}"
            row = count.inflated([exe if side == "git" else counter, *args], source, lambda: None, root, side)
            row["samples"] = [bench.measure(launcher, cmd, source, 1, False) for _ in range(5)]
            prefix.with_suffix(".json").write_text(json.dumps(row, indent=2))
            with source.open("rb") as stream:
                file_trace.profile(prefix, cmd, 100 if name == 'show' else 1, stdin=stream)
            prefix.with_suffix(".data").unlink()
        print(name, len(expected), "bytes equal")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--fori", type=Path, required=True)
    parser.add_argument("--inflate", type=Path)
    args = parser.parse_args()
    if not args.check and not args.inflate:
        parser.error("supply --inflate with the counter build")
    bench.A = Path(os.environ["FORI_GIT"]).resolve()
    binary = args.fori.resolve()
    counter = args.inflate.resolve() if args.inflate else None
    length = 101 if args.check else 100_001
    out = Path("log-profile").resolve()
    if not args.check:
        out.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
        root = Path.cwd()
        bench.environment(root)
        folder = root / 'deltas'
        folder.mkdir()
        with contextlib.chdir(folder):
            delta_headers.check_batches(root, out, binary, args.check)
        delta_headers.check_directions(root, out, binary, args.check)
        delta_headers.check_indexes(root, out, binary, args.check)
        folder = root / 'streams'
        folder.mkdir()
        with contextlib.chdir(folder):
            delta_headers.check_streams(root, out, binary, args.check)
        for padding in (512, 2000):
            folder = root / str(padding)
            folder.mkdir()
            with contextlib.chdir(folder):
                shallow(padding)
                for label, words in [('count', 'rev-list --count HEAD'), ('log', 'log'),
                                     ('path', 'log -- bench-history')]:
                    name = f'shallow-{padding}-{label}'
                    flags = words.split()
                    expected = bench.git(*flags)
                    if expected != sp.check_output([binary, *flags]):
                        raise RuntimeError(f'{name} output differs')
                    print(name, len(expected), 'bytes equal')
                    if not args.check:
                        for side, exe in [('git', bench.A), ('fori', binary)]:
                            probe(out / f'{name}-{side}', [exe, *flags], exe if side == 'git' else counter,
                                  root, 129, label == 'path', side)
        fixture(length)
        display(root, out, binary, counter, args.check)
        for graph in ("none", "graph", "bloom"):
            if graph != "none":
                bench.git("commit-graph", "write", "--reachable",
                          "--changed-paths" if graph == "bloom" else "--no-changed-paths")
            for label, argv in [('log', ['log']), ('dense', ['log', '--', 'dense']),
                                ('rare', ['log', '--', 'rare']), ('decorate', ['log', '--decorate']),
                                ('date', ['log', '--date=raw']), ('ids', ['log', '--format=%H']),
                                ('count', ['rev-list', '--count', 'HEAD']),
                                ('limit', ['rev-list', '--count', f'--max-count={length + 1}', 'HEAD'])]:
                for side, exe in [("git", bench.A), ("fori", binary)]:
                    cmd = [exe, *argv]
                    data = sp.check_output(cmd)
                    if side == "git":
                        expected = data
                    elif data != expected:
                        raise RuntimeError(f"{graph}/{label} output differs")
                    if not args.check:
                        probe(out / f"{graph}-{label}-{side}", cmd, exe if side == "git" else counter,
                              root, length, label in ("dense", "rare"), side)
                print(graph, label, len(data), "bytes equal")


if __name__ == "__main__":
    main()
