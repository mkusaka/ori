"""Check the fixed command inventory against the Rust dispatch table."""
from collections import Counter
from hashlib import sha256
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parent
# Sorted Git 2.98.0 git.c command names plus the programs listed in COMMANDS.md.
FIXED = 'd87eebee780060f0190c781ca7e0d02a9ad2fd14077e8a78ae2ffcbb2dbb5491'


def check():
    docs = (ROOT / 'COMMANDS.md').read_text()
    source = (ROOT / 'commands/src/lib.rs').read_text()
    table = source.split('const COMMANDS:', 1)[1].split('];', 1)[0]
    registered = Counter(re.findall(r'\(\s*b"([a-z0-9-]+)"\s*,', table))
    rows = {}
    errors = []
    for line in docs.splitlines():
        if not line.startswith('| `'):
            continue
        name, state, detail = map(str.strip, line.strip('|').split('|'))
        name = name.strip('`')
        if name in rows:
            errors.append(f'{name}: duplicate row')
        if state not in ('done', 'partly', 'refused', 'out of scope'):
            errors.append(f'{name}: invalid status {state!r}')
        if state == 'partly' and not detail:
            errors.append(f'{name}: missing refusal details')
        rows[name] = state
    if sha256('\n'.join(sorted(rows)).encode()).hexdigest() != FIXED:
        errors.append('command names differ from the fixed Git 2.98.0 inventory')
    for name in sorted(registered.keys() | rows.keys()):
        expected = int(rows.get(name) in ('done', 'partly'))
        if registered[name] != expected:
            errors.append(f'{name}: {rows.get(name, "not listed")}, {registered[name]} dispatch entries')
    if errors:
        raise SystemExit('\n'.join(errors))
    print(f'{len(rows)} commands, {len(registered)} registered')


if __name__ == '__main__':
    check()
