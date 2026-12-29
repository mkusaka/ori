"""Linux diagnostics only: exec to builtin entry, not elapsed time."""
import contextlib
import json
import os
from pathlib import Path
import platform
import re
import subprocess as sp
import sys
import tempfile

import bench
import startup
import symbol_order


# Stop before the first instruction of the builtin. Do not dump inferior
# buffers, environment variables or unfiltered debugger output to artifacts.
DEBUG = '''set pagination off
set confirm off
set breakpoint pending on
set startup-with-shell off
set debuginfod enabled off
set language c
starti
break *'{handler}'
catch syscall
python
import gdb, re, json
args = {args!r}
alloc = {{}}
for name, index in [('malloc',0),('calloc',1),('realloc',1),('aligned_alloc',1),('posix_memalign',2),('memalign',1)]:
    bp = gdb.Breakpoint(name, qualified=True)
    alloc[bp.number] = (name, index)
def arg(i):
    return int(gdb.parse_and_eval('(unsigned long)$' + args[i]))
while True:
    text = gdb.execute('continue', to_string=True)
    stop = re.search(r'Breakpoint (\\d+)', text)
    if stop and int(stop[1]) == 1:
        print('ENTRY done')
        break
    if stop and int(stop[1]) in alloc:
        if '@plt' in text:
            continue
        name, i = alloc[int(stop[1])]
        print('ENTRY', json.dumps([name, arg(i) * (arg(0) if name == 'calloc' else 1)]))
        continue
    call = re.search(r'call to syscall ([^ )]+)', text)
    if call:
        name = call[1]
        row = [name]
        if name in ('open','openat','openat2'):
            addr = arg(0 if name == 'open' else 1)
            row.append(gdb.Value(addr).cast(gdb.lookup_type('char').pointer()).string(errors='replace'))
        print('ENTRY', json.dumps(row))
    elif 'returned from syscall' not in text:
        raise RuntimeError('unexpected debugger stop')
end
quit
'''


def inventory(lines, loads, landmarks, page):
    # Lackey runs its own address space. Derive the slide from three executed
    # symbols, not the native process's ASLR or an assumed Valgrind base.
    entry, main, handler = landmarks
    ips = {int(line.split()[1].split(b',')[0], 16) for line in lines if line.startswith(b'I ')}
    slides = [pc-entry for pc in ips if (pc-entry) % page == 0 and
              pc-entry+main in ips and pc-entry+handler in ips]
    if len(slides) != 1:
        raise RuntimeError('ambiguous or missing executable slide')
    code, data = set(), set()
    lines.seek(0)
    for line in lines:
        if not line.startswith((b'I ', b' L ', b' M ', b' S ')):
            continue
        op, pair = line.split()
        pc, length = pair.split(b',')
        addr = int(pc, 16) - slides[0]
        if op == b'I' and addr == handler:
            break
        if any(lo <= addr < hi for lo, hi in loads):
            pages = range(addr // page, (addr + int(length) - 1) // page + 1)
            (code if op == b'I' else data).update(pages)
    if not code or not data:
        raise RuntimeError('missing executable accesses')
    return dict(page_size=page, instructions=sorted(code), data=sorted(data))


def collect(binary, side, label, root):
    args = startup.COMMANDS[label].split()
    cmd = [binary, *args]
    name = args[0].replace('-', '_')
    symbols = symbol_order.addresses(sp.check_output(['nm', binary], text=True).splitlines())
    handler, = [s for s in symbols if (s == 'cmd_'+name if side == 'git' else
                re.search(r'13fori_commands\d+' + name + r'3run(?:17h[0-9a-f]+E)?$', s))]
    script = root/'entry.gdb'
    regs = ['x0', 'x1', 'x2'] if platform.machine() == 'aarch64' else ['rdi', 'rsi', 'rdx']
    script.write_text(DEBUG.format(handler=handler, args=regs))
    raw = sp.check_output(['gdb', '-nx', '-batch', '-x', script, '--args', *cmd], text=True)
    if 'ENTRY done' not in raw:
        raise RuntimeError('missing native entry stop')
    events = [['execve', '<bin>/' + binary.name]]
    events.extend(json.loads(line[6:]) for line in raw.splitlines() if line.startswith('ENTRY ['))
    for row in events:
        if len(row) == 2 and isinstance(row[1], str):
            row[1] = row[1].replace(str(root), '<fixture>').replace(str(binary.parent), '<bin>')
    if not any(e[0].startswith('open') for e in events) or not any(e[0] == 'malloc' for e in events):
        raise RuntimeError('missing open or allocator events')
    headers = sp.check_output(['readelf', '-Wl', binary], text=True)
    loads = [(int(r[2], 16), int(r[2], 16)+int(r[5], 16)) for r in map(str.split, headers.splitlines())
             if r and r[0] == 'LOAD']
    marks = [symbols[key] for key in ('_start', 'main', handler)]
    path = root/'guest'
    output = sp.check_output(['valgrind', '--tool=lackey', '--trace-mem=yes', f'--log-file={path}', *cmd])
    if output != bench.git(*args):
        raise RuntimeError('output differs under Lackey')
    with path.open('rb') as lines:
        return dict(events=events, handler=handler, **inventory(lines, loads, marks, os.sysconf('SC_PAGE_SIZE')))


if __name__ == '__main__':
    bench.A = Path(os.environ['FORI_GIT']).resolve()
    candidate = Path(sys.argv[1]).resolve()
    out = Path('startup').resolve()
    with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
        root = Path.cwd()
        bench.environment(root)
        bench.fixture('small', root)
        for label in ('for-each-ref', 'show-ref', 'branch', 'tag', 'config-get', 'head'):
            for side, binary in [('git', bench.A), ('fori', candidate)]:
                row = collect(binary, side, label, root)
                (out/f'entry-{label}-{side}.json').write_text(json.dumps(row, indent=2))
                print(label, side, len(row['events']), 'events', len(row['instructions']), 'code pages', flush=True)
