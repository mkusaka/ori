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


PACKED = ('before', 'unpack-objects', 'rev-list', 'update', 'after')
LOOSE = ('loose-fetch', 'loose-unpack-objects', 'loose-rev-list')
KINDS = ('commit', 'tree', 'blob', 'tag')
METRICS = ('requests', 'unique', 'bytes', 'unique_bytes')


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
    return intersections(spans, native)


def intersections(spans, native):
    install = ('verify_received', 'install_loose') if native else ('unpack-objects',)
    check = ('walk_objects', 'boundary_parse') if native else ('rev-list',)
    expected = {'fetch', 'upload-pack', 'pack-objects', *install, *check}
    if not native:
        expected.add('consume_refs')
    if (not isinstance(spans, dict) or spans.keys() != expected
            or any(not isinstance(t, list) or len(t) != 2 or any(type(v) is not int for v in t) for t in spans.values())
            or spans['fetch'][0] != 0 or spans['fetch'][1] <= 0
            or any(not 0 <= start <= stop <= spans['fetch'][1] for start, stop in spans.values())):
        raise ValueError('invalid fetch interval')
    server, pack = spans['upload-pack'], spans['pack-objects']
    if not server[0] <= pack[0] <= pack[1] <= server[1]:
        raise ValueError('pack process outside server lifetime')

    def overlap(left, right):
        a, b = spans[left], spans[right]
        return max(0, min(a[1], b[1]) - max(a[0], b[0]))

    phases = install + check
    if native and any(spans[a][1] > spans[b][0] for a, b in zip(phases, phases[1:])):
        raise ValueError('overlapping or reversed phases within one main thread')
    return dict(spans_us=spans, server_install_us=sum(overlap('upload-pack', p) for p in install),
                server_check_us=sum(overlap('upload-pack', p) for p in check),
                install_check_us=sum(overlap(i, p) for i in install for p in check))


def receiver_events(lines):
    # Only the receiver writes pack lines. Its parent waits for each local
    # child on this fixture. A separate per-PID trace checks that attribution.
    packed = {name: [] for name in PACKED}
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
        if oid != actual or kind not in KINDS or not size.isdecimal():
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


def check_objects(receiver):
    if (not isinstance(receiver, dict) or receiver.keys() != {'objects', 'pid_checked'}
            or receiver['pid_checked'] is not True):
        raise ValueError('missing per-process receiver check')
    objects = receiver['objects']
    if (not isinstance(objects, dict) or not set(PACKED) <= objects.keys() <= set(PACKED + LOOSE)
            or not objects['rev-list']):
        raise ValueError('incomplete receiver phases')
    for phase, counts in objects.items():
        if not isinstance(counts, dict) or (phase in LOOSE and not counts):
            raise ValueError('invalid receiver object counters')
        seen = set()
        for kind in KINDS:
            keys = [f'{kind}_{metric}' for metric in METRICS]
            if counts.keys().isdisjoint(keys):
                continue
            if any(type(counts.get(k)) is not int or counts[k] < 0 for k in keys):
                raise ValueError('incomplete receiver object counters')
            seen.update(keys)
            requests, unique, size, distinct = (counts[k] for k in keys)
            # Each extra request repeats at most the entire distinct byte set.
            if (not 0 < unique <= requests or not distinct <= size <= distinct * (1 + requests - unique)
                    or unique == 1 and size != requests * distinct):
                raise ValueError('impossible receiver object totals')
        if seen != counts.keys():
            raise ValueError('unknown receiver object counter')


def check_pair(git, native):
    if 'receiver' in native or 'connectivity' in native:
        raise ValueError('Git receiver evidence on native client')
    if 'connectivity' in git:
        replay = git['connectivity']
        if (not isinstance(replay, dict) or replay.keys() != {'emitted', 'pack_accesses', 'distinct_offsets'}
                or any(type(n) is not int for n in replay.values()) or replay['emitted'] != 3
                or not 0 < replay['distinct_offsets'] <= replay['pack_accesses']):
            raise ValueError('invalid connectivity replay')
    if 'receiver' in git or 'timeline' in git or 'timeline' in native:
        check_objects(git.get('receiver'))
        if 'connectivity' not in git:
            raise ValueError('missing connectivity replay')
        for row in (git, native):
            trace = row.get('timeline')
            if (not isinstance(trace, dict) or trace != intersections(trace.get('spans_us'), row is native)
                    or any(type(v) is not int for k, v in trace.items() if k != 'spans_us')):
                raise ValueError('inconsistent fetch intersections')
    return 'connectivity' in git, 'receiver' in git


def report(git, native, counts_only):
    if 'connectivity' in git:
        replay = git['connectivity']
        print(f"  Git replay emitted/packed requests/distinct offsets: {replay['emitted']}/"
              f"{replay['pack_accesses']}/{replay['distinct_offsets']}")
    if 'receiver' not in git:
        return
    print('  Git receiver by PID (requests/unique/logical B/unique B within phase):')
    for phase in PACKED + LOOSE:
        counts = git['receiver']['objects'].get(phase, {})
        groups = [kind + ' ' + '/'.join(str(counts[f'{kind}_{m}']) for m in METRICS)
                  for kind in KINDS if f'{kind}_requests' in counts]
        print(f"  - {phase}: {', '.join(groups) or 'none'}")
    if counts_only:
        return
    for client, row in [('Git', git), ('fori', native)]:
        trace = row['timeline']
        times = ', '.join(f'{label} {stop - start}' for label, (start, stop) in trace['spans_us'].items())
        print(f'  {client} restored intervals µs: {times}')
        print(f"  {client} overlap µs server/install, server/check, install/check: "
              f"{trace['server_install_us']}/{trace['server_check_us']}/{trace['install_check_us']}")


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
