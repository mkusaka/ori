#!/usr/bin/env python3
"""Lists the commands in the cases of compat/diff whose exit status the line itself does not show.

usage: statuses.py [-l] [FILE]...    default: all cases; -l prints each command, not only the numbers

A line of a case has the status of its last command. That of another one is lost behind `;`, in a pipe,
in $(...), in a condition or before ||, unless $? is used directly after it. compat/diff/run.py
sees all of them by observing the programs; "not observed" are those that it cannot see, too.

This knows as much of the shell as the cases need. Commands that a script or function starts are not
listed: run.py observes them as well.
"""
import re, sys
from pathlib import Path

CASES = Path(__file__).resolve().parents[1] / "diff/cases"
KEYWORDS = {"do", "then", "else", "elif", "if", "while", "until", "!", "{", "time", "exec", "command", "env"}
UNDER_TEST = re.compile(r"(git[\w-]*|scalar)$")


def closing(text, at):
    """The position of the parenthesis that ends what begins at `at`."""
    depth, quote = 1, None
    while at < len(text):
        c = text[at]
        if c == "\\" and quote != "'":
            at += 1
        elif quote:
            quote = None if c == quote else quote
        elif c in "'\"":
            quote = c
        elif c in "()":
            depth += 1 if c == "(" else -1
            if not depth:
                return at
        at += 1
    return at


def parts(text):
    """The commands of a list with what follows each: ; & | && || or nothing. Commands in (...) stay together."""
    found, start, at, quote = [], 0, 0, None
    while at < len(text):
        c = text[at]
        if c == "\\" and quote != "'":
            at += 1
        elif text.startswith("$(", at) and quote != "'":
            at = closing(text, at + 2)
        elif quote:
            quote = None if c == quote else quote
        elif c in "'\"`":
            quote = c
        elif c == "(":
            at = closing(text, at + 1)
        elif c in ";|&\n" and not (c == "&" and (text[at - 1:at] in "<>" or text[at + 1:at + 2] == ">")):
            end = c * 2 if text[at + 1:at + 2] == c else c
            found.append((text[start:at].strip(), end))
            at += len(end) - 1
            start = at + 1
        at += 1
    return [x for x in [*found, (text[start:].strip(), "")] if x[0]]


def inner(text):
    """What is in $(...) or `...`."""
    at, quote = 0, None
    while at < len(text):
        c = text[at]
        if c == "\\" and quote != "'":
            at += 1
        elif c == "'" and quote != '"' or c == '"' and quote != "'":
            quote = None if quote else c
        elif text.startswith("$(", at) and not text.startswith("$((", at) and quote != "'":
            end = closing(text, at + 2)
            yield text[at + 2:end]
            at = end
        elif c == "`" and quote != "'":
            end = text.find("`", at + 1)
            end = len(text) if end < 0 else end
            yield text[at + 1:end]
            at = end
        at += 1


def commands(text, shown=True):
    """Each command under test, and whether its status is that of the whole or is used next. `shown`: that of the whole is."""
    items = parts(text)
    for i, (command, end) in enumerate(items):
        following = items[i + 1][0] if i + 1 < len(items) else ""
        used = "$?" in following and end in (";", "\n", "&&", "||")
        # `a && b`: that of `a` is the one of both if it fails.
        last = i
        while items[last][1] == "&&" and last + 1 < len(items):
            last += 1
        after = items[last + 1][0] if last + 1 < len(items) else ""
        ends = shown if last + 1 == len(items) else "$?" in after and items[last][1] in (";", "\n")
        visible = used or ends and end in ("&&", "")
        if end in (";", "\n") and all(re.fullmatch(r"done|fi|esac|\}", x) for x, _ in items[i + 1:]) and i + 1 < len(items):
            visible = shown  # of the last round only; see below
        word = command
        condition = loop = False
        while m := re.match(r"(\w+=(?:'[^']*'|\"(?:\\.|[^\"])*\"|\$\((?:[^()]|\([^()]*\))*\)|\\.|[^\s'\"])*)\s+|(\S+)\s+", word):
            if m[1]:
                word = word[m.end():]
            elif m[2] in KEYWORDS:
                condition |= m[2] in ("if", "elif", "while", "until", "!")
                loop |= m[2] == "do"
                word = word[m.end():]
            else:
                break
        name = re.split(r"[\s<>]", word, maxsplit=1)[0]
        if word.startswith("("):
            yield from commands(word[1:closing(word, 1)], visible and not condition)
        elif UNDER_TEST.match(name.rsplit("/", 1)[-1]):
            yield command, visible and not condition and not (loop and not used)
        assignment = re.fullmatch(r"\w+=\$\(.*\)|\w+=`.*`", command, re.S)
        for text_inside in inner(command):
            yield from commands(text_inside, bool(assignment) and visible)


def main():
    listing, names = "-l" in sys.argv[1:], [x for x in sys.argv[1:] if x != "-l"]
    files = [Path(x) for x in names] or sorted(p for p in CASES.iterdir() if not p.suffix)
    total = lost = lines_lost = lines = blind = 0
    for file in files:
        for number, line in enumerate(file.read_text().splitlines(), 1):
            if not line or line.startswith("#"):
                continue
            lines += 1
            script = re.sub(r"^(known|waits):", "", line)
            hidden = [c for c, visible in commands(script) if not visible]
            total += sum(1 for _ in commands(script))
            lost += len(hidden)
            lines_lost += bool(hidden)
            unseen = line.startswith("waits:") or "$!" in line
            blind += unseen and len(hidden)
            if listing:
                for command in hidden:
                    print(f"{file.name}:{number}:{' not observed:' if unseen else ''} {command}")
    print(f"{lines} lines, {total} commands under test; status not shown by the line: {lost} in {lines_lost} lines, not observed: {blind}")


if __name__ == "__main__":
    main()
