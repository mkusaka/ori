"""Separate process lifetimes from object counts on the restored one-behind receiver."""

from collections import Counter, defaultdict
from datetime import datetime
import json
import os
from pathlib import Path
import re
import subprocess as sp
import tempfile

import bench


def timeline(events, native):
    # Git can leave upload-pack unreaped until after unpack-objects exits.
    # Use the server's own exit, not the client's child_exit observation.
    intervals = {}
    commands = {}
    regions = {'verify_received', 'install_loose', 'walk_objects', 'boundary_parse'} if native else {'consume_refs'}
    wanted = {'fetch', 'upload-pack', 'pack-objects'}
    if not native:
        wanted.update(('unpack-objects', 'rev-list'))
    for e in events:
        if e.get('thread') != 'main':
            continue
        kind, sid = e['event'], e['sid']
        if kind in ('start', 'cmd_name', 'exit'):
            record = commands.setdefault(sid, {})
            if kind in record:
                raise ValueError('duplicate process event')
            record[kind] = e
        elif '/' not in sid and kind in ('region_enter', 'region_leave') and e.get('label') in regions:
            region = intervals.setdefault(e['label'], [])
            if len(region) != int(kind == 'region_leave'):
                raise ValueError('ambiguous fetch region')
            region.append(e['time'])
    for sid, record in commands.items():
        name = record.get('cmd_name', {}).get('name')
        if name not in wanted:
            continue
        if (name in intervals or record.get('exit', {}).get('code') != 0 or 'start' not in record
                or ('/' not in sid) != (name == 'fetch')):
            raise ValueError('ambiguous fetch process')
        intervals[name] = [record['start']['time'], record['exit']['time']]
    if intervals.keys() != wanted | regions or any(len(pair) != 2 for pair in intervals.values()):
        raise ValueError('missing fetch interval')
    origin = datetime.fromisoformat(intervals['fetch'][0])
    spans = {name: [round((datetime.fromisoformat(t) - origin).total_seconds() * 1e6) for t in pair]
             for name, pair in intervals.items()}
    if any(not 0 <= start <= stop <= spans['fetch'][1] for start, stop in spans.values()):
        raise ValueError('invalid fetch interval')

    def overlap(left, right):
        a, b = spans[left], spans[right]
        return max(0, min(a[1], b[1]) - max(a[0], b[0]))

    install = ('verify_received', 'install_loose') if native else ('unpack-objects',)
    check = ('walk_objects', 'boundary_parse') if native else ('rev-list',)
    if any(overlap(*pair) for pair in (install, check) if len(pair) == 2):
        raise ValueError('overlapping phases within one main thread')
    return dict(spans_us=spans, server_install_us=sum(overlap('upload-pack', p) for p in install),
                server_check_us=sum(overlap('upload-pack', p) for p in check),
                install_check_us=sum(overlap(i, p) for i in install for p in check))


def receiver_events(lines):
    # Only the receiver writes pack lines. Its parent waits for each local
    # child on this fixture. A separate per-PID trace checks that attribution.
    roles = ('before', 'unpack-objects', 'rev-list', 'update', 'after')
    packed = {name: [] for name in roles}
    processes = {}
    children = {}
    phase = 'before'
    for line in lines:
        if not line.startswith(b'{'):
            path, offset = line.rstrip(b'\n').rsplit(b' ', 1)
            if not path.endswith(b'.pack') or not offset.isdigit():
                raise ValueError('invalid packed receiver access')
            packed[phase].append((Path(os.fsdecode(path)).name, int(offset)))
            continue
        e = json.loads(line)
        if '/' in e['sid']:
            continue
        if e['event'] == 'cmd_name' and e['name'] == 'fetch':
            processes['fetch'] = int(e['sid'].rsplit('-P', 1)[1], 16)
        if e['event'] == 'child_start':
            argv = e['argv']
            if argv[0] != 'git':
                continue
            role, = [arg for arg in argv if arg in ('rev-list', 'unpack-objects')]
            if (phase != 'before' or role in processes or (role == 'rev-list') != ('unpack-objects' in processes)
                    or role == 'rev-list' and not {'--objects', '--stdin', '--quiet', '--connectivity-check=full'} <= set(argv)):
                raise ValueError('unexpected receiver child')
            children[e['child_id']] = phase = role
        elif e['event'] == 'child_exit' and e['child_id'] in children:
            if phase != children.pop(e['child_id']) or e['code'] != 0:
                raise ValueError('invalid receiver child exit')
            processes[phase] = e['pid']
            phase = 'update' if phase == 'rev-list' else 'before'
        elif e['event'] == 'region_leave' and e.get('label') == 'consume_refs':
            if phase != 'update':
                raise ValueError('missing connectivity child')
            phase = 'after'
    if phase != 'after' or children or len(set(processes.values())) != 3 or not packed['rev-list']:
        raise ValueError('incomplete receiver trace')
    return processes, packed


def process_accesses(directory, log, processes, packed):
    # strace -ff separates PIDs. Match the successful descriptor rather
    # than a path mention in a failed probe or an arbitrary write buffer.
    loose = defaultdict(list)
    for name, pid in processes.items():
        expected = packed[name] if name != 'fetch' else packed['before'] + packed['update'] + packed['after']
        offsets = []
        with (directory / f'calls.{pid}').open() as lines:
            for line in lines:
                if line.startswith('write(') and f'<{log}>' in line.partition(',')[0]:
                    match = re.search(r'/(pack-[0-9a-f]+\.pack) (\d+)\\n", (\d+)\)\s+= (\d+)$', line)
                    if match:
                        if match[3] != match[4]:
                            raise ValueError('short pack trace write')
                        offsets.append((match[1], int(match[2])))
                if line.startswith('openat(') and 'O_RDONLY' in line:
                    match = re.search(r'= \d+<(.+)/([0-9a-f]{2})/([0-9a-f]{38}|[0-9a-f]{62})>$', line)
                    if match and Path(match[1]) == Path.cwd() / '.git/objects':
                        loose[name].append(match[2] + match[3])
        if offsets != expected:
            raise ValueError(f'{name}: packed phase differs from process writes')
    return loose


def object_counts(packed, loose):
    # Map exact receiver pack and offset to OID. Query only requested
    # objects, not every body or every delta base in the pack.
    names = dict.fromkeys(key for keys in packed.values() for key in keys)
    for index in Path('.git/objects/pack').glob('*.idx'):
        with index.open('rb') as stream:
            listing = sp.check_output([bench.A, 'show-index'], stdin=stream)
        for line in listing.splitlines():
            offset, oid, *_ = line.split()
            key = index.with_suffix('.pack').name, int(offset)
            if key in names:
                if names[key] is not None:
                    raise ValueError('ambiguous packed offset')
                names[key] = oid.decode()
    if None in names.values():
        raise ValueError('unmapped packed access')
    groups = {phase: [names[key] for key in keys] for phase, keys in packed.items()}
    groups.update({'loose-' + name: ids for name, ids in loose.items()})
    ids = sorted({oid for values in groups.values() for oid in values})
    output = sp.check_output([bench.A, 'cat-file', '--batch-check'], input=''.join(i + '\n' for i in ids).encode())
    objects = {}
    for oid, line in zip(ids, output.decode().splitlines(), strict=True):
        actual, kind, size = line.split()
        if oid != actual or kind not in ('tree', 'commit', 'blob', 'tag') or not size.isdecimal():
            raise ValueError('invalid object metadata')
        objects[oid] = kind, int(size)
    result = {}
    for phase, values in groups.items():
        counts = Counter()
        for oid, times in Counter(values).items():
            kind, size = objects[oid]
            counts[kind + '_requests'] += times
            counts[kind + '_unique'] += 1
            counts[kind + '_bytes'] += times * size
            counts[kind + '_unique_bytes'] += size
        result[phase] = dict(counts)
    return result


def inspect_git(cmd, data, root, *, by_pid=False):
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        directory = Path(tmp).resolve()
        log = directory / 'access'
        # The source may have a byte-identical pack with the same basename.
        server = directory / 'server'
        server.write_text('#!/bin/sh\nunset GIT_TRACE_PACK_ACCESS\nexec "$BENCH_GIT" "$@"\n')
        server.chmod(0o700)
        env = dict(os.environ, GIT_TRACE_PACK_ACCESS=str(log), GIT_TRACE_BARE='1', GIT_TRACE2_EVENT=str(log),
                   FORI_SERVER=str(server), BENCH_GIT=str(bench.A))
        env.pop('GIT_TRACE2_PARENT_SID', None)
        prefix = ['strace', '-qq', '-ff', '-y', '-s', '1024', '-e', 'trace=write,openat', '-o', directory / 'calls']
        with data.open('rb') as stream:
            sp.run([*(prefix if by_pid else []), *cmd], stdin=stream, env=env, capture_output=True, check=True)
        with log.open('rb') as lines:
            processes, packed = receiver_events(lines)
        loose = process_accesses(directory, log, processes, packed) if by_pid else {}
        return dict(pid_checked=by_pid, objects=object_counts(packed, loose))
