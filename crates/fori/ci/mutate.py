#!/usr/bin/env python3
"""Disables safety checks around deletions and replacements, one at a time.

    mutate.py list [--root DIR]
    mutate.py run --copy DIR --results FILE [--pick N,N,...] -- TEST-COMMAND...
    mutate.py shard I/N --copy DIR --results FILE [--minutes M]
    mutate.py table RESULTS...

A site is an `if` that leaves early shortly before a call that removes or
renames something, an `if` on a stamp or lock check that encloses such a call,
or a `check`/`verify` call whose error ends the function. Each mutation is
made in the copy of the sources given with --copy, never in this tree.
TEST-COMMAND runs there through sh and must build what it tests; `{crate}`
and `{site}` are replaced. A failing build is "not compiled", a failing test
"killed", otherwise "survived".

shard takes every N-th of the sites chosen by QUOTAS. It first builds with a
marker at each of them and runs the crate tests and all SUITES unmutated: that
is the proof that they pass, and tells which of them reach which site. Each
guard then runs only those, fastest first, up to the first failure. A site
nothing reaches is "not reached"; one the time budget leaves no room for is
"not run". FORI and FORI_GIT name the binaries, the former inside --copy.
"""
import argparse
import collections
import os
import re
import signal
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
EFFECT = re.compile(r'\b(remove_file|remove_dir(_all)?|unlink(at)?|rename(at)?(_with|_new|_new_at)?|move_new)\s*\(')
CHECK = re.compile(r'\b(check\w*|verify\w*|matches|unchanged|same|moved|may_unlink|ensure\w*|owns)\b\s*\(')
LEAVE = re.compile(r'\b(return|continue|break)\b|\bErr\s*\([^;]*\?\s*;')
# Files that delete or publish repository data come first.
ORDER = ('core/src/files', 'refs/src/publish', 'refs/src', 'odb/src/receive', 'commands/src/prune', 'commands/src/repack',
         'commands/src/gc', 'commands/src/effects', 'work/src', 'index/src', 'commands/src')
REACH = 15
# How many sites of each area a sharded run takes: deletions and replacements of
# user data, references, packs and the index. Guards around a removal come before
# plain checks, which are spread evenly over the files of the area.
QUOTAS = (
    ('core/src/files', 12), ('refs/src/publish', 20), ('refs/src/table', 10), ('refs/src', 10),
    ('odb/src', 6), ('commands/src/prune', 9), ('commands/src/repack', 14), ('commands/src/gc', 11),
    ('commands/src/multi_pack_index', 9), ('work/src/checkout', 8), ('commands/src/effects/index', 4),
    ('commands/src/effects/clean', 4), ('commands/src/clean', 2), ('commands/src/effects/sequence', 3),
    ('commands/src/effects', 6),
)
# Fastest first, after the tests of the guard's own crate.
SUITES = (
    ('fetch_interrupted', 'python3 -B tests/compat/fetch_interrupted.py "$FORI"'),
    ('faults', 'for op in add commit index-pack; do python3 -B tests/compat/faults.py '
     '--upstream "$FORI_GIT" --fori "$FORI" --trials 8 --command $op || exit 1; done'),
    ('overlap', 'python3 -u tests/compat/overlap.py -j 3'),
    # io_errors.py and, for commit-staged, commit_retirement.py.
    ('io_errors', 'python3 -B tests/compat/faults.py --upstream "$FORI_GIT" --fori "$FORI" --io-errors '
     '--effects gc-full repack-all repack-rollup prune-loose packed-refs commit-staged clean-dir'),
    ('checkout_publication', 'python3 -Bu tests/compat/checkout_publication.py'),
    ('path_overlap', 'python3 -Bu tests/compat/path_overlap.py'),
)
BUILD = ('cargo build --locked -p fori -p fori-net --bins --features fori-net/plain-http'
         ' && cargo build --locked --target-dir target --manifest-path net/tls/Cargo.toml -p fori-tls')


def blank(text):
    """The text with comments and literals blanked, at the same offsets."""
    literal = r'//[^\n]*|b?r(#*)".*?"\1|b?"(\\.|[^"\\])*"|b?\'(\\.[^\']*|[^\\\'])\''
    return re.sub(literal, lambda m: re.sub(r'[^\n]', ' ', m[0]), text, flags=re.S)


def closing(code, at):
    depth = 0
    for i in range(at, len(code)):
        depth += code[i] in '([{'
        depth -= code[i] in ')]}'
        if not depth:
            return i
    return len(code)


def condition(code, start):
    """The offset of the brace that opens the block of the `if` at start."""
    depth = 0
    for i in range(start, len(code)):
        depth += code[i] in '(['
        depth -= code[i] in ')]'
        if code[i] == '{':
            if not depth and not re.match(r'[^=;]*\}\s*=', code[i:]):
                return i
            depth += 1
        depth -= code[i] == '}'


def guards(code):
    """(offset, kind, replaced length, replacement) for each site in blanked source."""
    for test in reversed(list(re.finditer(r'#\[(test|cfg\(test\))\][^;{]*?\{', code))):
        end = closing(code, test.end() - 1) + 1
        code = code[:test.start()] + re.sub(r'[^\n]', ' ', code[test.start():end]) + code[end:]
    for m in re.finditer(r'\bif\b\s*', code):
        brace = condition(code, m.end())
        if brace is None or '=>' in code[m.end():brace]:
            continue
        cond = code[m.end():brace]
        end = closing(code, brace)
        body = code[brace:end]
        let = re.search(r'\blet\b', cond)
        after = '\n'.join(code[end + 1:].split('\n')[:REACH])
        after = re.split(r'\n\s*(pub(\([a-z]+\))? )?fn ', after)[0]
        if LEAVE.search(body) and EFFECT.search(after) and not EFFECT.search(body):
            yield m.end(), 'leave', (cond.rstrip(), 'false && ' + ('{}' if let else '({})'))
        elif not let and CHECK.search(cond) and EFFECT.search(body):
            yield m.end(), 'enclose', (cond.rstrip(), 'true || ({})')
    if not EFFECT.search(code):
        return
    for m in CHECK.finditer(code):
        start = max(code.rfind(c, 0, m.start()) for c in ';{}') + 1
        end = closing(code, m.end() - 1)
        tail = re.match(r'(\s*\.map_err\s*\()?', code[end + 1:])
        if tail[1]:
            end = closing(code, end + tail.end())
        head = code[start:m.start()]
        if re.match(r'\?;', code[end + 1:]) and not re.search(r'\blet\b|=|\breturn\b|\bfn\b|\(\s*$|\|', head):
            yield end + 1, 'call', ('?;', '.ok();')


def sites(root):
    found = []
    for path in sorted(root.glob('*/src/**/*.rs')):
        name = path.relative_to(root).as_posix()
        if path.name == 'tests.rs' or '/tests/' in name:
            continue
        text = path.read_text()
        for at, kind, (old, new) in sorted(guards(blank(text))):
            line = text.count('\n', 0, at) + 1
            rank = next((i for i, prefix in enumerate(ORDER) if name.startswith(prefix)), len(ORDER))
            old = text[at:at + len(old)]
            found.append((rank, name, line, kind, at, old, new.replace('{}', old)))
    return sorted(found)


def pick(found):
    """The numbers of the sites a sharded run takes, in the order of QUOTAS."""
    taken = []
    for prefix, quota in QUOTAS:
        area = [n for n, site in enumerate(found) if site[1].startswith(prefix) and n not in taken]
        first = [n for n in area if found[n][3] != 'call'][:quota]
        rest = [n for n in area if n not in first]
        want = min(quota - len(first), len(rest))
        taken += first + [rest[i * len(rest) // want] for i in range(want)]
    return taken


def patched(text, replacements):
    """The text with every (offset, old, new) applied, offsets referring to the original."""
    for at, old, new in sorted(replacements, reverse=True):
        text = text[:at] + new + text[at + len(old):]
    return text


def marked(site, marker):
    """The site unchanged in behaviour, creating the directory marker when reached."""
    _, _, _, kind, at, old, new = site
    mark = f'let _ = ::std::fs::create_dir("{marker}");'
    if kind == 'call':
        return at, old, f'{old} {mark}'
    return at, old, f'{{ {mark} true }} && {old if new == "false && " + old else f"({old})"}'


def execute(command, root, timeout):
    """The exit status, None after a timeout, and the output; no child outlives it."""
    with subprocess.Popen(command, shell=True, cwd=root, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          text=True, errors='replace', start_new_session=True) as child:
        try:
            output, _ = child.communicate(timeout=timeout)
            return child.returncode, output
        except subprocess.TimeoutExpired:
            return None, ''
        finally:
            if child.poll() is None:
                os.killpg(child.pid, signal.SIGKILL)


def shard(args, found):
    """One shard: prove the suites and learn what they reach, then mutate its sites."""
    deadline = time.monotonic() + args.minutes * 60
    index, count = map(int, args.what[0].split('/'))
    numbers = pick(found)[index::count]
    root = args.copy
    reach = root.resolve() / 'reach'
    reach.mkdir(exist_ok=True)
    originals = {found[n][1]: (root / found[n][1]).read_text() for n in numbers}
    crates = {n: 'fori-' + found[n][1].split('/')[0] for n in numbers}
    suites = [(f'tests of {crate}', f'cargo test --locked -p {crate}') for crate in sorted(set(crates.values()))]
    suites += SUITES
    reached, seconds = collections.defaultdict(list), {}

    def record(outcome, number, log=None):
        _, name, line, kind, _, old, _ = found[number]
        with args.results.open('a') as out:
            print(f'{outcome}\t{number}\t{name}:{line}\t{kind}\t{" ".join(old.split())[:90]}', file=out, flush=True)
        if log is not None:
            args.results.with_name(f'site-{number}.log').write_text(log[-20000:])

    def run(name, command, timeout):
        started = time.monotonic()
        done, output = execute(command, root, timeout)
        taken = time.monotonic() - started
        print(f'{name}: exit {done} in {taken:.0f}s', flush=True)
        return done, output, taken

    for name, text in originals.items():
        (root / name).write_text(patched(text, [marked(found[n], reach / str(n)) for n in numbers
                                               if found[n][1] == name]))
    for name, command in [('build', BUILD), *suites]:
        done, output, seconds[name] = run(name, command, args.timeout)
        if done != 0:
            sys.exit(f'{name} fails without a mutation:\n{output[-20000:]}')
        with args.results.open('a') as out:
            print(f'seconds\t{name}\t{seconds[name]:.0f}', file=out)
        for marker in reach.iterdir():
            reached[int(marker.name)].append(name)
            marker.rmdir()
    for name, text in originals.items():
        (root / name).write_text(text)

    for number in numbers:
        _, name, _, _, at, old, new = found[number]
        # Only the tests of the guard's own crate count, as in the order of suites.
        todo = [(s, c) for s, c in suites
                if s in reached[number] and (not s.startswith('tests of ') or s == f'tests of {crates[number]}')]
        if not todo:
            record('not reached', number)
            continue
        if time.monotonic() + seconds['build'] + seconds[todo[0][0]] > deadline:
            record('not run', number)
            continue
        (root / name).write_text(patched(originals[name], [(at, old, new)]))
        try:
            done, output, _ = run('build', BUILD, args.timeout)
            if done != 0:
                record('not compiled' if 'could not compile' in output else 'build failed', number, output)
                continue
            left = []
            for suite, command in todo:
                if time.monotonic() + seconds[suite] > deadline:
                    left.append(suite)
                    continue
                # A mutation can hang a writer: do not let it take the rest of the shard with it.
                done, output, _ = run(suite, command, min(args.timeout, 2 * seconds[suite] + 60))
                if done != 0:
                    timeout = ' (timeout)' if done is None else ''
                    record(f'killed: {suite}{timeout}', number, output)
                    break
            else:
                record(f'survived (not run: {", ".join(left)})' if left else 'survived', number)
        finally:
            (root / name).write_text(originals[name])


def table(paths):
    """The results of all shards as Markdown."""
    lines = [line.split('\t') for path in paths for line in Path(path).read_text().splitlines()]
    rows = [row for row in lines if row[0] != 'seconds']
    # A shard which was cut off leaves no row: name what it did not report.
    found, reported = sites(ROOT), {int(row[1]) for row in rows}
    for number in sorted(set(pick(found)) - reported):
        _, name, line, kind, _, old, _ = found[number]
        rows.append(['no result', str(number), f'{name}:{line}', kind, ' '.join(old.split())[:90]])
    seconds = {}
    for _, suite, taken in (row for row in lines if row[0] == 'seconds'):
        seconds.setdefault(suite, []).append(int(taken))
    print('| unmutated | shards | longest, seconds |\n|---|---|---|')
    for suite, taken in sorted(seconds.items(), key=lambda item: max(item[1])):
        print(f'| {suite} | {len(taken)} | {max(taken)} |')
    print('\n| outcome | guards |\n|---|---|')
    for outcome, count in sorted(collections.Counter(row[0] for row in rows).items()):
        print(f'| {outcome} | {count} |')
    print('\n| outcome | site | kind | condition |\n|---|---|---|---|')
    for outcome, _, site, kind, condition in sorted(rows, key=lambda row: (row[0] != 'survived', row[0], row[2])):
        condition = condition.replace('|', '\\|')
        print(f'| {outcome} | {site} | {kind} | `{condition}` |')


def main():
    parser = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    parser.add_argument('mode', choices=('list', 'run', 'shard', 'table'))
    parser.add_argument('what', nargs='*', help='the test command of run, I/N of shard, the files of table')
    parser.add_argument('--minutes', type=float, default=50)
    parser.add_argument('--root', type=Path, default=ROOT)
    parser.add_argument('--copy', type=Path)
    parser.add_argument('--results', type=Path)
    parser.add_argument('--pick')
    parser.add_argument('--timeout', type=int, default=1800)
    args = parser.parse_intermixed_args()
    if args.mode == 'table':
        return table(args.what)
    root = args.copy or args.root
    if args.mode != 'list' and (not args.copy or args.copy.resolve() == ROOT or not args.what):
        parser.error(f'{args.mode} needs a separate --copy and an argument')
    found = sites(root)
    if args.mode == 'shard':
        return shard(args, found)
    numbers = [int(n) for n in args.pick.split(',')] if args.pick else range(len(found))
    for number in numbers:
        _, name, line, kind, at, old, new = found[number]
        label = f'{number}\t{name}:{line}\t{kind}\t{" ".join(old.split())[:90]}'
        if args.mode == 'list':
            print(label, (root / name).read_text().split('\n')[line - 1].strip()[:100] if kind == 'call' else '')
            continue
        path = root / name
        text = path.read_text()
        path.write_text(text[:at] + new + text[at + len(old):])
        try:
            crate = 'fori-' + name.split('/')[0]
            command = ' '.join(args.what).replace('{crate}', crate).replace('{site}', str(number))
            done, output = execute(command, root, args.timeout)
        finally:
            path.write_text(text)
        if done is None:
            outcome = 'killed (timeout)'
        elif not done:
            outcome = 'survived'
        elif 'could not compile' in output:
            outcome = 'not compiled'
        else:
            outcome = 'killed'
        with (args.results or Path('/dev/stdout')).open('a') as out:
            print(f'{outcome}\t{label}', file=out, flush=True)
        if args.results:
            args.results.with_name(f'site-{number}.log').write_text(output[-20000:])


if __name__ == '__main__':
    sys.exit(main())
