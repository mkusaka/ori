#!/usr/bin/env python3
"""Disables safety checks around deletions and replacements, one at a time.

    mutate.py list [--root DIR]
    mutate.py run --copy DIR --results FILE [--pick N,N,...] -- TEST-COMMAND...

A site is an `if` that leaves early shortly before a call that removes or
renames something, an `if` on a stamp or lock check that encloses such a call,
or a `check`/`verify` call whose error ends the function. Each mutation is
made in the copy of the sources given with --copy, never in this tree.
TEST-COMMAND runs there through sh and must build what it tests; `{crate}`
and `{site}` are replaced. A failing build is "not compiled", a failing test
"killed", otherwise "survived".
"""
import argparse
import os
import re
import signal
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
EFFECT = re.compile(r'\b(remove_file|remove_dir(_all)?|unlink(at)?|rename(at)?(_with|_new|_new_at)?|move_new)\s*\(')
CHECK = re.compile(r'\b(check\w*|verify\w*|matches|unchanged|same|moved|may_unlink|ensure\w*|owns)\b\s*\(')
LEAVE = re.compile(r'\b(return|continue|break)\b|\bErr\s*\([^;]*\?\s*;')
# Files that delete or publish repository data come first.
ORDER = ('core/src/files', 'refs/src/publish', 'refs/src', 'odb/src/receive', 'commands/src/prune', 'commands/src/repack',
         'commands/src/gc', 'commands/src/effects', 'work/src', 'index/src', 'commands/src')
REACH = 15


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


def main():
    parser = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    parser.add_argument('mode', choices=('list', 'run'))
    parser.add_argument('--root', type=Path, default=ROOT)
    parser.add_argument('--copy', type=Path)
    parser.add_argument('--results', type=Path)
    parser.add_argument('--pick')
    parser.add_argument('--timeout', type=int, default=900)
    parser.add_argument('command', nargs='*')
    args = parser.parse_args()
    root = args.copy or args.root
    if args.mode == 'run' and (not args.copy or args.copy.resolve() == ROOT or not args.command):
        parser.error('run needs a separate --copy and a test command')
    found = sites(root)
    pick = [int(n) for n in args.pick.split(',')] if args.pick else range(len(found))
    for number in pick:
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
            command = ' '.join(args.command).replace('{crate}', crate).replace('{site}', str(number))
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
