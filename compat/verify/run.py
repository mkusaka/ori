#!/usr/bin/env python3
"""Runs the proofs of docs/verification.md with their negative controls, on macOS and Linux.

    ORI_WORK=... run.py [--timeout SECONDS] [--jobs N] [--memory GB] [--no-controls] [--share I/N] [--changed COMMIT]
                        [--results FILE] [--list | --list-tools | --shares SECONDS] [ID...]

The table is in proofs.py. A proof runs on the sources as they are. A control then
runs the same proof on a copy of the sources with one change that breaks the
property, and has to fail with the message given there: a copy that does not
compile, or a run that ends for another reason, does not count. Running out of
time or memory is a failure in both cases. So is a harness that does not show
that its end is reached.

Each proof and each control is an item of its own. One successful Verus invocation can
cover several IDs for the same unmodified root. --share takes a part of the items,
--changed those that a change since a commit can affect: their row in the table,
a current Verus input, a Kani harness dependency, or a file in costs.tsv. --results keeps status, time,
memory and files of each item; count.py puts such files together and compares
them.

The tools are those below $ORI_WORK/tools, installed by tools.sh. The logs go to
$ORI_WORK/runs/verify.
"""

import argparse
import json
import os
import platform
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HERE = "compat/verify/"
WORK = Path(os.environ.get("ORI_WORK", ROOT / ".work")).resolve()
TOOLS = WORK / "tools"
LOGS = WORK / "runs/verify"
COSTS = ROOT / HERE / "costs.tsv"
JOBS = "3"
MACHINE = "aarch64" if platform.machine() in ("arm64", "aarch64") else "x86_64"
LINUX = sys.platform == "linux"
VERUS = TOOLS / f"verus/verus-{'arm64' if MACHINE == 'aarch64' else 'x86'}-{'linux' if LINUX else 'macos'}/verus"
VERUS_TOOLCHAIN = f"1.100.1-{MACHINE}-{'unknown-linux-gnu' if LINUX else 'apple-darwin'}"
MIRI_TESTS = (
    'path::components',
    'tree_modes_match_exact_spellings_and_normalize_historical_modes',
    'tree_names_stop_at_nul_and_reject_slashes',
    'parse::tests::count_still_validates_all_complete_parent_fields',
    'varint::biased_groups_preserve_following_bytes_and_reject_overflow',
    'pack::header_tests::a_contiguous_header_needs_one_cursor_access',
    'pack::header_tests::invalid_headers_preserve_the_streaming_failure_position',
    'pack::header_tests::ofs_at_the_first_object_keeps_the_exact_cursor_at_both_width_limits',
    'pack::header_tests::only_interrupted_fills_retry',
)
TEMPORAL = HERE + 'fori_lock_progress.rs'
TEMPORAL_CRATE = 'verus_temporal_logic'
# Time for an item that has none in costs.tsv.
UNKNOWN = 60
RESULT_HEADER = 'item\tresult\tmessages\tseconds\tGB\tfiles'


def table(source):
    names = {}
    exec(compile(source, "proofs.py", "exec"), names)  # noqa: S102 -- a file of this repository, of any commit
    return names["PROOFS"]


def items_of(proofs):
    """Name -> (ID, tool, harness or file, functions that are used, control or None)."""
    items = {}
    for ident, tool, harness, uses, controls in proofs:
        for i, control in enumerate([None, *controls]):
            name = f"{ident}{f'-control{i}' if i else ''} {harness}"
            if name in items:
                sys.exit(f"{name} is there twice")
            items[name] = ident, tool, harness, uses, control
    return items


def costs():
    """Name -> (seconds, files) of an earlier run."""
    if not COSTS.is_file():
        return {}
    rows = (line.split("\t") for line in COSTS.read_text().splitlines()[1:])
    return {name: (float(seconds), files.split()) for name, seconds, _, files in rows}


def git(*argv):
    return subprocess.run(["git", *argv], cwd=ROOT, check=True, stdout=subprocess.PIPE).stdout.decode()


def verus_files(tree, path):
    """Verus roots use direct #[path] imports and sibling modules, not nested imports."""
    source = (tree / path).read_text()
    direct = re.compile(r'^(?:#\[path = "((?:\.\./)+crates/[\w/.-]+)"\]\n)?mod (\w+);$', re.M)
    files = {path}
    for target, module in direct.findall(source):
        name = os.path.normpath(Path(path).parent / (target or module + '.rs'))
        if name.startswith('../'):
            return files, False
        files.add(name)
    # If the harness outgrows this layout, keep running it on every push.
    imports = r'\b(?:mod|include|include_str|include_bytes)\b|#\s*\[\s*path\b|cfg_attr\(.*\bpath\s*='
    complete = not re.search(imports, direct.sub('', source)) and all(
        (tree / name).is_file() and not re.search(imports, (tree / name).read_text()) for name in files - {path})
    return files, complete


def kani_inputs(items, known):
    """Collect evidence before filtering by ID, control or share.

    CBMC check locations can miss called code. A mutation identifies a file
    even when the check itself is reported in a different module. Keep all
    targets for a shared function name: these are labels, not Rust paths.
    """
    targets = defaultdict(set)
    files = defaultdict(set)
    for name, (_, tool, harness, _, control) in items.items():
        if tool != 'kani':
            continue
        files[harness].update(known.get(name, (0, []))[1])
        if control:
            function, path = control[:2]
            files[harness].add(path)
            targets[function].add(path)
    for _, tool, harness, uses, control in items.values():
        if tool == 'kani' and not control:
            files[harness].add('crates/gitcore/src/lib.rs')
            for function in uses:
                files[harness].update(targets.get(function, ()))
    return files


def affected(items, commit, *, plan=None):
    """Inspect only requested roots, but resolve Kani dependencies against the full plan."""
    if plan is None:
        plan = items
    changed = {name for name in git("diff", "--name-only", "-z", "--no-renames", commit).split("\0") if name}
    if changed & {"Cargo.lock", "Cargo.toml", "crates/gitcore/Cargo.toml", HERE + "tools.sh"}:
        return items
    known, before = costs(), {}
    if HERE + "proofs.py" in changed:
        try:
            before = items_of(table(git("show", f"{commit}:{HERE}proofs.py")))
        except subprocess.CalledProcessError:
            pass  # It was not there.
    else:
        before = plan
    # Kani builds gitcore, not the independent fori workspace or the Verus roots.
    # Table rows and mutation paths are checked separately below.
    may_affect_kani = any(
        not (path.startswith('crates/fori/') or path.startswith(HERE) and path.endswith('.rs'))
        for path in changed - {HERE + 'proofs.py', 'docs/verification.md'}
    )
    inputs = kani_inputs(plan, known)
    previous = inputs if before is plan else kani_inputs(before, known)
    result, imports = {}, {}
    for name, item in items.items():
        ident, tool, harness, uses, control = item
        positive = f'{ident} {harness}'
        if tool == 'miri':
            files = {path for path in changed if path.startswith('crates/fori/')}
        elif tool in ("verus", "kani-file"):
            files = set(known.get(name, (0, []))[1]) | set(known.get(positive, (0, []))[1])
            path = harness.split('::', 1)[0]
            if path not in imports:
                imports[path] = verus_files(ROOT, path)
            current, complete = imports[path]
            if not complete:
                result[name] = item
                continue
            files |= current | uses
            if control:
                files.add(control[1])
        elif tool == 'loom':
            files = uses | {harness}
        else:
            # Mutation targets supplement, never replace, recorded inputs.
            files = inputs[harness]
            if files != previous.get(harness) or (may_affect_kani and not known.get(positive, (0, []))[1]):
                result[name] = item
                continue
        # Exercise Verus input discovery and the smallest Kani proof when the runner changes.
        if before.get(name) != item or files & changed or HERE + "run.py" in changed and (tool != 'kani' or ident == 'E01'):
            result[name] = item
    return result


def work_units(items):
    """Verus verifies a whole root in one invocation, even if it covers several IDs."""
    known = costs()
    groups = {}
    for name, (_, tool, harness, _, control) in items.items():
        key = harness if tool == 'verus' and not control else name
        groups.setdefault(key, []).append(name)
    return [(max(known.get(name, (UNKNOWN,))[0] for name in names), names) for names in groups.values()]


def shares(items, count):
    """Divides the items so that all shares take about the same time."""
    result = [[0, []] for _ in range(count)]
    for seconds, names in sorted(work_units(items), reverse=True):
        least = min(result, key=lambda share: share[0])
        least[0] += seconds
        least[1].extend(names)
    return [{name: items[name] for name in items if name in names} for _, names in result]


def environment():
    env = dict(os.environ)
    for name in ("RUSTC_WRAPPER", "RUSTFLAGS", "RUSTUP_TOOLCHAIN"):
        env.pop(name, None)
    env |= {
        "RUSTUP_HOME": str(TOOLS / "rustup"),
        "CARGO_HOME": str(TOOLS / "cargo"),
        "KANI_HOME": str(TOOLS / "kani-home"),
        "CARGO_BUILD_JOBS": JOBS,
        "PATH": f"{TOOLS / 'cargo/bin'}:{env['PATH']}",
    }
    return env


class Watch(threading.Thread):
    """Notes how much memory CBMC takes for each harness, and stops it above the limit."""

    def __init__(self, target, limit, harnesses):
        super().__init__(daemon=True)
        # As the mangled name in the arguments ends. The hash of the crate in it can look like anything.
        self.names = {f"{len(name)}{name}.out": name for name in (harness.rsplit("::", 1)[1] for harness in harnesses)}
        self.target, self.limit, self.peak, self.stopped, self.done = str(target), limit, {}, set(), threading.Event()

    def run(self):
        while not self.done.wait(1):
            listed = subprocess.run(["ps", "-axww", "-o", "pid=,rss=,command="], stdout=subprocess.PIPE, check=False).stdout.decode(errors="replace")
            for line in listed.splitlines():
                fields = line.split(None, 2)
                if len(fields) < 3:  # Some processes have no command.
                    continue
                pid, rss, command = fields
                # Only our own: the program that is checked is below the target directory of this run.
                if not re.match(r"\S*\bcbmc ", command) or f" {self.target}/" not in command:
                    continue
                name = next((name for end, name in self.names.items() if end in command), None)
                if not name:
                    continue
                size = int(rss) / 1024 / 1024
                self.peak[name] = max(size, self.peak.get(name, 0))
                if self.limit and size > self.limit:
                    self.stopped.add(name)
                    try:
                        os.kill(int(pid), signal.SIGKILL)
                    except ProcessLookupError:
                        pass


def finish(argv, extra, log, timeout, cwd=None):
    """Runs a command; returns its exit code, or None after the timeout, and what it printed."""
    with open(log, "wb") as out:
        proc = subprocess.Popen(argv, cwd=cwd or LOGS, env=environment() | extra, stdin=subprocess.DEVNULL, stdout=out,
                                stderr=subprocess.STDOUT, start_new_session=True)
        try:
            code = proc.wait(timeout)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, 9)
            proc.wait()
            code = None
    return code, log.read_text(errors="replace")


# A result is 'proved', 'failed' (the property was refuted) or 'no result: ...',
# with the messages, seconds, GB and files.


def by_thread(text):
    """What each thread printed, one after the other; the lines of all of them are mixed."""
    threads = {}
    for line in text.splitlines():
        if m := re.match(r"Thread (\d+): ?(.*)", line):
            threads.setdefault(m[1], []).append(m[2])
    return "\n".join(line for lines in threads.values() for line in lines) + "\n"


def judge(part, log):
    # A panic of the standard library may have no text; the function where it happens says what it is.
    found = [f"panic in {place}" if m.startswith("This is a placeholder message") and place else m.strip('"')
             for m, place in re.findall(r"^Failed Checks: (.*)(?:\n File: .*, in (.*))?", part, re.M)]
    covered = re.search(r"\*\* (\d+) of (\d+) cover properties satisfied", part)
    if re.search(r"^VERIFICATION:- SUCCESSFUL$", part, re.M) and re.search(r"^ \*\* 0 of \d+ failed", part, re.M):
        # The last one is that the end is reached.
        if not covered:
            return "no result: not shown that the end is reached", []
        return "proved" if covered[1] == covered[2] else "no result: a cover property is not satisfied", []
    if re.search(r"^VERIFICATION:- FAILED$", part, re.M) and found:
        return "failed", found
    return f"no result: see {log.name}", []


def kani(tree, target, harnesses, log, args):
    """The results of the harnesses."""
    argv = ["cargo", "kani", "--manifest-path", str(tree / "crates/gitcore/Cargo.toml"), "--target-dir", str(target), "--lib",
            "-Z", "stubbing", "-Z", "unstable-options", "--harness-timeout", f"{args.timeout}s", "--exact"]
    argv += [arg for harness in harnesses for arg in ("--harness", harness)]
    # CBMC only follows constants in arrays of up to 64 elements by itself; a vector with room for more made proofs many times slower.
    argv += ["--cbmc-args", "--max-field-sensitivity-array-size", "1024"]
    if args.jobs > 1:
        argv[2:2] = ["-j", str(args.jobs), "--output-format=terse"]
    watch = Watch(target, args.memory, harnesses)
    watch.start()
    _, text = finish(argv, {}, log, 3600 + args.timeout * len(harnesses))
    watch.done.set()
    watch.join()
    if args.jobs > 1:
        text = by_thread(text)
    parts = re.split(r"^Checking harness ([\w:]+)\.\.\.$", text, flags=re.M)
    parts = dict(zip(parts[1::2], parts[2::2]))
    results = {}
    for harness in harnesses:
        part, short = parts.get(harness, ""), harness.rsplit("::", 1)[1]
        status, found = judge(part, log)
        if short in watch.stopped:
            status, found = f"no result: more than {args.memory:g} GB", []
        seconds = re.search(r"^Verification Time: ([\d.]+)s", part, re.M)
        # The places of the checks and of the loops. Only the long form lists them.
        files = set(re.findall(r"(?:^\s*- Location: |\bfile )(?:/\S*/)?(crates/gitcore/\S+?\.rs)\b", part, re.M))
        results[harness] = status, found, float(seconds[1]) if seconds else 0, watch.peak.get(short, 0), files
    return results


def kani_file(harness, control, log, args):
    """Run a standalone root with direct production imports, without building a workspace."""
    path, name = harness.rsplit('::', 1)
    files, complete = verus_files(ROOT, path)
    if not complete or control and control[1] not in files:
        sys.exit(f"{harness}: expected only direct source inputs, including the mutation target")
    start = time.monotonic()
    with tempfile.TemporaryDirectory(dir=log.parent) as directory:
        tree = Path(directory)
        broken_copy(tree, [control[1:4]] if control else [], files)
        argv = ["kani", "--exact", "--harness", name, path]
        code, text = finish(argv, {}, log, args.timeout, cwd=tree)
    status, messages = judge(text, log)
    if not (code == 0 and status == 'proved' or code == 1 and status == 'failed' and control
            and all(re.fullmatch(control[4], msg) for msg in messages)):
        status = f"no result: see {log.name}"
    return status, messages, time.monotonic() - start, 0, files


# A single Verus invocation can refute one obligation and exhaust the solver
# on another. Only proof diagnostics from the pinned verifier count, even
# when one of several messages matches the mutation's expected expression.
PROOF_ERRORS = {
    'assertion failed',
    'postcondition not satisfied',
    'precondition not satisfied',
    'requires not satisfied',
    'invariant not satisfied before loop',
    'invariant not satisfied at end of loop body',
    'loop invariant not satisfied',
    'decreases not satisfied at end of loop',
    'decreases not satisfied at continue',
    'possible arithmetic underflow/overflow',
    'possible bit shift underflow/overflow',
    'precondition not met: index in bounds for this access',
    'unable to prove post-condition of closure',
    'Call to non-static function fails to satisfy `callee.requires(args)`',
}


def refuted(messages):
    return bool(messages) and all(
        message in PROOF_ERRORS or re.fullmatch(r'could not show invariant `\w+` on the `post` state', message)
        for message in messages
    )


def verus_result(code, text, log):
    missing = f'no result: see {log.name}'
    # The summary counts failed queries, not diagnostics. A single query
    # can report multiple legitimate failures, in either order.
    summaries = re.findall(r'^verification results:: (\d+) verified, (\d+) errors$', text, re.M)
    if len(summaries) != 1 or code not in (0, 1):
        return missing, []
    verified, errors = map(int, summaries[0])
    messages = [msg for msg in re.findall(r'^error: (.*)', text, re.M)
                if not re.fullmatch(r'aborting due to \d+ previous errors?(?:; \d+ warnings? emitted)?', msg)]
    if re.search(r'^error\[|^thread .*panicked|^fatal runtime error:', text, re.M):
        return missing, messages
    if code == 0 and verified and not errors and not messages:
        return 'proved', []
    if code == 1 and errors and refuted(messages):
        return 'failed', messages
    return missing, messages


def expected(status, messages, control, tool='verus'):
    if control:
        return status == 'failed' and any(re.fullmatch(control[4], msg) for msg in messages)
    return status == ('tested' if tool == 'miri' else 'proved') and not messages


def build_temporal(args):
    lib = LOGS / f'lib{TEMPORAL_CRATE}.rlib'
    vir = LOGS / f'{TEMPORAL_CRATE}.vir'
    source = TOOLS / f'{TEMPORAL_CRATE}-0.1.1/src/lib.rs'
    log = LOGS / 'temporal-library.log'
    code, text = finish([str(VERUS), '--crate-type=lib', '--edition', '2021', '--num-threads', JOBS,
                         '--crate-name', TEMPORAL_CRATE, '--compile', '--export', str(vir),
                         '-o', str(lib), str(source)], {'RUSTUP_TOOLCHAIN': VERUS_TOOLCHAIN}, log, args.timeout)
    if verus_result(code, text, log)[0] != 'proved':
        sys.exit(f'Temporal library did not verify: {log}')
    return ['--extern', f'{TEMPORAL_CRATE}={lib}', '--import', f'{TEMPORAL_CRATE}={vir}']


def verus(tree, path, log, args, cache=None):
    argv = [str(VERUS), "--crate-type=lib", "--edition", "2024", "--num-threads", JOBS, str(tree / path)]
    if path == TEMPORAL:
        argv += args.temporal
    start = time.monotonic()
    files, complete = verus_files(tree, path)
    inputs = None
    if cache is not None and complete:
        # Only this process, with one verifier and set of options. Compare exact input bytes.
        inputs = {name: (tree / name).read_bytes() for name in files}
        if path in cache and cache[path][0] == inputs:
            _, previous, text = cache[path]
            print(f"{log.name}: reusing {previous} for {path}", flush=True)
            log.write_text(text)
            return "proved", [], 0, 0, files
    code, text = finish(argv, {"RUSTUP_TOOLCHAIN": VERUS_TOOLCHAIN}, log, args.timeout)
    rest = time.monotonic() - start, 0, files
    status, messages = verus_result(code, text, log)
    if status == 'proved' and inputs is not None and all((tree / name).read_bytes() == data for name, data in inputs.items()):
        cache[path] = inputs, log.name, text
    return status, messages, *rest


def verus_control(path, control, log, args):
    """One fresh tree per mutation. Only Kani needs the workspace for every build."""
    files, complete = verus_files(ROOT, path)
    if complete and control[1] not in files:
        sys.exit(f"{control[1]} is not an input of {path}")
    with tempfile.TemporaryDirectory(dir=log.parent) as directory:
        tree = Path(directory)
        broken_copy(tree, [control[1:4]], files if complete else None)
        return verus(tree, path, log, args)


def miri(control, log, args):
    workspace = 'crates/fori'
    start = time.monotonic()
    with tempfile.TemporaryDirectory(dir=log.parent) as directory:
        tree = Path(directory) if control else ROOT
        if control:
            files = filter(None, git('ls-files', '-z', '--cached', '--others', '--exclude-standard', '--', workspace).split('\0'))
            broken_copy(tree, [control[1:4]], files)
        crates = ('core',) if control else ('core', 'diff', 'history', 'index', 'odb')
        tests = MIRI_TESTS[:1] if control else MIRI_TESTS
        target = tree / 'miri-target' if control else WORK / 'verify/miri-target'
        argv = ['cargo', '+nightly-2026-12-27', 'miri', 'test', '--locked', '--lib', '--target-dir', str(target)]
        argv += [arg for crate in crates for arg in ('-p', f'fori-{crate}')]
        argv += ['--', '--exact', '--test-threads=1', *tests]
        code, text = finish(argv, {}, log, min(1200, args.timeout), cwd=tree / workspace)
    passed = re.findall(r'^test (\S+) \.\.\. ok$', text, re.M)
    status, found = f'no result: see {log.name}', []
    if code == 0 and sorted(passed) == sorted(tests):
        status = 'tested'
    elif code == 101 and control and re.search(r'^test path::components \.\.\. FAILED$', text, re.M):
        if re.search(r"^thread 'path::components'.*panicked at core/src/path.rs:", text, re.M):
            status, found = 'failed', ['path component assertion failed']
    return status, found, time.monotonic() - start, 0, {f'{workspace}/Cargo.lock', f'{workspace}/Cargo.toml'}


def broken_copy(tree, changes, files=None):
    """Makes `tree` a copy of the sources with some changes. Files that are the same
    keep their time, so that only the changed crate is compiled again."""
    if files is None:
        files = filter(None, git("ls-files", "-z", "--cached", "--others", "--exclude-standard").split("\0"))
    for name in files:
        source, copy = ROOT / name, tree / name
        if not source.is_file():
            continue
        data = source.read_bytes()
        for path, old, new in changes:
            if name == path:
                text = data.decode()
                if text.count(old) != 1:
                    sys.exit(f"{path}: the text to break occurs {text.count(old)} times: {old!r}")
                data = text.replace(old, new).encode()
        if not copy.is_file() or copy.read_bytes() != data:
            copy.parent.mkdir(parents=True, exist_ok=True)
            copy.write_bytes(data)


def loom(path, files, control, log, args):
    files = files | {path}
    start = time.monotonic()
    with tempfile.TemporaryDirectory(dir=log.parent) as directory:
        tree = Path(directory) if control else ROOT
        if control:
            broken_copy(tree, [control[1:4]], files)
        code, text = finish(['cargo', '+' + VERUS_TOOLCHAIN, 'test', '--locked', '--lib', '--manifest-path',
                             str(tree / path), '--target-dir', str(WORK / 'verify/loom'), '--', '--test-threads=1'],
                            {'RUST_BACKTRACE': '0'}, log, args.timeout)
    if code == 0 and 'test result: ok. 1 passed; 0 failed;' in text:
        status, messages = 'proved', []
    elif code == 101 and 'test result: FAILED. 0 passed; 1 failed;' in text and control and (failure := re.search(
            rf'^{control[4]}$', text, re.M)):
        status, messages = 'failed', [failure[0]]
    else:
        status, messages = f'no result: see {log.name}', []
    return status, messages, time.monotonic() - start, 0, files


def rounds(controls, inputs):
    """Compile independent mutations together, never changing a peer's known inputs."""
    result = []
    for name, (_, _, harness, uses, control) in controls.items():
        for others in result:
            if all(other != harness and control[0] not in dependencies and mutation[0] not in uses
                   and control[1] not in inputs[other] and mutation[1] not in inputs[harness]
                   for other, dependencies, mutation in others.values()):
                break
        else:
            others = {}
            result.append(others)
        others[name] = harness, uses, control
    return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--timeout", type=int, default=3600, help="for each harness")
    parser.add_argument("--jobs", type=int, default=1, help="harnesses of Kani at once; the files of an item are only known with 1")
    parser.add_argument("--memory", type=float, default=0, help="GB for each harness")
    parser.add_argument("--no-controls", action="store_true")
    parser.add_argument("--share", help="I/N: this part of the items")
    parser.add_argument("--changed", metavar="COMMIT", help="only what the changes since then can affect")
    parser.add_argument("--results", type=Path)
    parser.add_argument("--list", action="store_true", help="print the items and end")
    parser.add_argument("--list-tools", action="store_true", help="print the tools required by the selected items and end")
    parser.add_argument("--shares", type=int, metavar="SECONDS", help="print the shares of about this length as a matrix for Actions and end")
    parser.add_argument("ids", nargs="*", help="IDs, or names of harnesses")
    args = parser.parse_args()

    plan = items_of(table((ROOT / HERE / "proofs.py").read_text()))
    wanted = {i: {name for name, item in plan.items() if i == item[0] or i == item[2].rsplit("::", 1)[-1]} for i in args.ids}
    if unknown := [i for i, names in wanted.items() if not names]:
        sys.exit(f"no proof for {', '.join(unknown)}")
    selected = set().union(*wanted.values())
    items = {name: item for name, item in plan.items()
             if (not args.ids or name in selected) and not (args.no_controls and item[4])}
    if args.changed:
        items = affected(items, args.changed, plan=plan)
    if args.shares:
        units = work_units(items)
        # Each share has to install the tools and to compile, so that small ones are not worth it.
        total = sum(seconds for seconds, _ in units)
        count = min(len(units), max(1, round(total / args.shares))) if units else 0
        print(json.dumps({"share": list(range(1, count + 1)), "of": [count] if count else []}))
        return
    if args.share:
        i, n = map(int, args.share.split("/"))
        items = shares(items, n)[i - 1]
    if args.list_tools:
        print(' '.join(sorted({item[1] for item in items.values()})))
        return
    # Known now instead of after an hour of proofs.
    for name, item in items.items():
        if item[4] and (count := (ROOT / item[4][1]).read_text().count(item[4][2])) != 1:
            sys.exit(f"{name}: the text to break occurs {count} times in {item[4][1]}")
    if args.list:
        print("".join(f"{name}\n" for name in items), end="")
        return

    LOGS.mkdir(parents=True, exist_ok=True)
    copy = WORK / "verify/broken"
    shutil.rmtree(copy, ignore_errors=True)
    bad = 0
    if args.results:
        args.results.write_text(RESULT_HEADER + '\n')

    def report(name, result):
        nonlocal bad
        status, found, seconds, size, files = result
        control = items[name][4]
        found = list(dict.fromkeys(found))
        ok = expected(status, found, control, items[name][1])
        bad += not ok
        print(f"{'ok ' if ok else 'BAD'} {name:60} {': '.join([status, *filter(None, ['; '.join(found)])])}"
              f" ({seconds:.0f} s, {size:.1f} GB)", flush=True)
        if args.results:
            with args.results.open("a") as out:
                out.write("\t".join([name, f"{'ok' if ok else 'BAD'} {status}", "; ".join(sorted(found)), f"{seconds:.0f}", f"{size:.1f}",
                                     " ".join(sorted(files))]) + "\n")

    proofs = {name: item for name, item in items.items() if item[1] == "kani" and not item[4]}
    if proofs:
        results = kani(ROOT, WORK / "verify/target", [item[2] for item in proofs.values()], LOGS / "kani.log", args)
        for name, item in proofs.items():
            report(name, results[item[2]])
    controls = {name: item for name, item in items.items() if item[1] == "kani" and item[4]}
    for i, some in enumerate(rounds(controls, kani_inputs(plan, costs())), 1):
        broken_copy(copy, [control[1:4] for *_, control in some.values()])
        results = kani(copy, WORK / "verify/target-broken", [harness for harness, *_ in some.values()], LOGS / f"kani-controls{i}.log", args)
        for name, (harness, *_) in some.items():
            report(name, results[harness])
    cache = {}
    if any(item[2] == TEMPORAL for item in items.values()):
        args.temporal = build_temporal(args)
    for name, (_, tool, path, uses, control) in items.items():
        log = LOGS / f"{name.split()[0]}.log"
        if tool == 'kani-file':
            report(name, kani_file(path, control, log, args))
        elif tool == 'verus':
            status, found, seconds, size, files = (verus_control(path, control, log, args) if control
                                                   else verus(ROOT, path, log, args, cache))
            report(name, (status, found, seconds, size, files | uses))
        elif tool == 'miri':
            report(name, miri(control, log, args))
        elif tool == 'loom':
            report(name, loom(path, uses, control, log, args))
    print(f"{len(items)} items, {bad} without the expected result")
    sys.exit(bool(bad))


if __name__ == "__main__":
    main()
