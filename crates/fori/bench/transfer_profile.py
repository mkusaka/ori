"""Decompose clone, fetch and push on the real bench fixtures, outside timed pairs.

Linux CI: --a /path/to/git --b /path/to/fori --size small|go|go-200.
--smoke checks the recordings without timing or strace. The replay starts a
real stateful receive-pack with exactly the bytes the sender wrote; no client
wait or SSH startup. Server and sender can overlap, so don't subtract medians.
"""

import argparse
import collections
import json
import os
from pathlib import Path
import re
import statistics
import subprocess as sp
import tempfile

import bench
import cases
import fetch_structure
import file_trace
import push_wire


def connectivity(root, old, tip):
    # Retain the received objects but replay with the pre-fetch negative refs.
    # This is the disposable client, not the source or a saved snapshot.
    bench.git('update-ref', 'refs/remotes/origin/main', old.strip(), tip.strip())
    argv = ['rev-list', '--objects', '--stdin', '--not', '--exclude-hidden=fetch', '--all', '--alternate-refs']
    ids = sp.check_output([bench.A, *argv, '--no-object-names'], input=tip).splitlines()
    if len(ids) != 3 or tip.strip() not in ids:
        raise ValueError('expected one commit, root tree and blob')
    trace = root / 'pack-access'
    trace.unlink(missing_ok=True)
    sp.run([bench.A, *argv, '--quiet', '--connectivity-check=full'], input=tip, check=True,
           env=dict(os.environ, GIT_TRACE_PACK_ACCESS=str(trace), GIT_TRACE_BARE='1'))
    accesses = []
    for line in trace.read_bytes().splitlines():
        path, offset = line.rsplit(None, 1)
        if not path.endswith(b'.pack') or not offset.isdigit():
            raise ValueError('invalid pack access trace')
        accesses.append((path, int(offset)))
    if not accesses:
        raise ValueError('missing packed boundary control')
    return dict(emitted=len(ids), pack_accesses=len(accesses), distinct_offsets=len(set(accesses)))


def events(cmd, root, data, *, little=None):
    trace = root / "events"
    trace.unlink(missing_ok=True)
    env = dict(os.environ, GIT_TRACE2_EVENT=str(trace))
    if little is not None:
        env.pop('GIT_TRACE2_PARENT_SID', None)
        env['GIT_TRACE2_EVENT_NESTING'] = '20'
    with data.open("rb") as stdin:
        sp.run(
            cmd,
            stdin=stdin,
            stdout=sp.DEVNULL,
            check=True,
            env=env,
        )
    rows = []
    records = [json.loads(line) for line in trace.read_bytes().splitlines()]
    if little is not None:
        little['timeline'] = fetch_structure.timeline(records, cmd[0] != bench.A)
        print('fetch-ssh-little', little['client'], little['timeline'])
    for item in records:
        if item["event"] == "child_start":
            rows.append(
                dict(args=item["argv"][:4], pid=item["sid"], child=item["child_id"])
            )
        if item["event"] == "child_exit":
            for row in reversed(rows):
                if (row["pid"], row["child"]) == (item["sid"], item["child_id"]):
                    row["seconds"] = item["t_rel"]
                    break
    return rows


def repeated_bytes(ranges):
    # Subtract the union once, regardless of process or order.
    end = repeated = 0
    for start, stop in sorted(ranges):
        repeated += max(0, min(end, stop) - start)
        end = max(end, stop)
    return repeated


def walk_summary(row, detail, timed):
    # The per-read events and per-object clocks have different overheads.
    # Compare work before combining counts, and keep both out of phase times.
    for probe in (detail, timed):
        for key in ('closure_objects', 'closure_reused_lookups', 'boundary_headers', 'boundary_blob_edges',
                    'boundary_scan_reads', 'boundary_scan_bytes', 'boundary_workers', 'boundary_direct_rows', 'boundary_direct_hits'):
            if not probe.get(key) or probe[key] != row.get(key):
                raise ValueError(f'walk probe changed {key}')
    durations = [us for name, us in timed['fetch_phases_us'] if name == 'walk_objects']
    if len(durations) != 1 or any(len(timed.get(k, [])) != 1 for k in bench.WORK_FIELDS):
        raise ValueError('expected one timed walk')
    sizes = detail.get('buffered_tree_bytes', [])
    work = {key: timed[key][0] for key in bench.WORK_FIELDS}
    work.update(walk_us=durations[0], buffered=len(sizes), buffered_bytes=sum(sizes),
                below_260=sum(n < 260 for n in sizes))
    check_walk(work, row['closure_objects'], row['boundary_blob_edges'])
    return work


def check_walk(work, visits, blob_edges=()):
    fields = {*bench.WALK_FIELDS, 'walk_us', 'buffered', 'buffered_bytes', 'below_260'}
    nested = fields.union(bench.TREE_FIELDS)
    witness = nested.union(bench.WITNESS_FIELDS)
    streams = witness.union(bench.STREAM_FIELDS)
    if (not isinstance(work, dict) or set(work) not in (fields, nested, witness, streams, streams.union(bench.REFILL_FIELDS))
            or len(visits) != 1
            or any(type(n) is not int or n < 0 for n in work.values())):
        raise ValueError('invalid walk work')
    if 'walk_seed_trees' in work:
        seeds, edges, inherited = (work[k] for k in bench.WITNESS_FIELDS)
        # An inherited visit needs a previously verified seed and a tree
        # edge. Repeated children and stops need not cause another visit.
        # Every outgoing tree or blob entry contains at least a SHA-1 ID.
        if (not isinstance(blob_edges, (list, tuple)) or len(blob_edges) > 1
                or any(type(n) is not int or n <= 0 for n in blob_edges)
                or inherited > edges or (edges or blob_edges) and (not seeds or inherited >= work['walk_trees'])
                or (edges + sum(blob_edges)) * 20 > work['walk_tree_bytes']):
            raise ValueError('inconsistent tree witness work')
    # These three timers are nested in body, not additional walk phases.
    if 'tree_count' in work:
        measured = sum(work[k] for k in bench.TREE_FIELDS if k.endswith('_ns'))
        if (work['tree_count'] != work['buffered'] or work['tree_bytes'] != work['buffered_bytes']
                or work['tree_compressed'] < work['tree_count'] or measured > work['walk_body_ns']
                or not work['tree_count'] and (measured or work['tree_compressed'])):
            raise ValueError('inconsistent buffered tree work')
    if 'tree_split_count' in work:
        for metric in bench.STREAM_METRICS:
            total = sum(work[f'tree_{kind}_{metric}'] for kind in bench.STREAM_TYPES)
            if total != work[f'tree_{metric}']:
                raise ValueError(f'inconsistent tree stream {metric}')
        for kind in bench.STREAM_TYPES:
            count, size, compressed, elapsed = (work[f'tree_{kind}_{k}'] for k in bench.STREAM_METRICS)
            # Zlib header and trailer, plus at least two bytes of DEFLATE.
            # One final stored block also carries a flag byte and LEN/NLEN.
            if (compressed < 8 * count or size > count * (32 << 20) or not count and (compressed or elapsed)
                    or kind == 'stored' and (size > 65535 * count or compressed != size + 11 * count)):
                raise ValueError(f'impossible {kind} tree stream')
    if 'tree_refilled' in work:
        trees, calls, size, elapsed = (work[k] for k in bench.REFILL_FIELDS)
        if (trees > work['tree_split_count'] or trees > calls or bool(trees) != bool(calls)
                or not calls <= size <= calls * 65536 or elapsed > work['tree_split_decode_ns']
                or not calls and elapsed):
            raise ValueError('inconsistent tree refill work')
    # The enclosing Trace2 duration is rounded to microseconds.
    if sum(work[k] for k in fields if k.endswith('_ns')) > (work['walk_us'] + 1) * 1000:
        raise ValueError('walk timers exceed enclosing phase')
    short, buffered, trees = work['below_260'], work['buffered'], work['walk_trees']
    minimum = (buffered - short) * 260
    maximum = short * 259 + (buffered - short) * (32 << 20)
    if (not short <= buffered <= trees <= visits[0]
            or not minimum <= work['buffered_bytes'] <= min(maximum, work['walk_tree_bytes'])
            or (trees == buffered and work['buffered_bytes'] != work['walk_tree_bytes'])):
        raise ValueError('inconsistent walk tree counts')


def parse_summary(row, timed):
    # Only use the phase clock from the same restored fetch as the inner timers.
    phases = timed.get('fetch_phases_us', [])
    path = [name for name, _ in phases]
    if (path != [name for name, _ in row.get('fetch_phases_us', [])] or path.count('boundary_parse') != 1
            or not row.get('boundary_workers') or timed.get('boundary_workers') != row['boundary_workers']
            or any(len(timed.get(k, [])) != 1 for k in bench.PARSE_FIELDS)):
        raise ValueError('expected one timed boundary parse on the original path')
    work = {key: timed[key][0] for key in bench.PARSE_FIELDS}
    work.update({k: timed[k] for k in bench.INTERVAL_FIELDS if k in timed})
    work['parse_us'] = dict(phases)['boundary_parse']
    check_parse(work, row)
    return work


def check_intervals(work, row, workers):
    columns = [work.get(k) for k in bench.INTERVAL_FIELDS]
    if any(not isinstance(col, list) or len(col) != workers or any(type(n) is not int or n < 0 for n in col)
           for col in columns):
        raise ValueError('incomplete boundary scan intervals')
    starts, stops, sizes, prefixes = columns
    spans = [stop - start for start, stop in zip(starts, stops)]
    targets = row['pack_overlap']['sources']['targets']
    chunk = (targets + workers - 1) // workers
    if (min(spans) <= 0 or max(stops) > work['range_scope_ns']
            or sum(spans) != work['range_sum_ns'] or max(spans) != work['range_max_ns']
            or min(sizes) == 0 or [sum(sizes)] != row.get('boundary_scan_bytes')
            or sum(prefixes) != work['prefix_count']
            or any(count > min(chunk, targets - i * chunk) for i, count in enumerate(prefixes))):
        raise ValueError('inconsistent boundary scan intervals')


def check_parse(work, row):
    sources = row.get('pack_overlap', {}).get('sources', {})
    path = [name for name, _ in row.get('fetch_phases_us', [])]
    fields = {*bench.PARSE_FIELDS, 'parse_us'}
    if 'boundary_workers' not in row:
        fields.difference_update(bench.RANGE_FIELDS)
    elif isinstance(work, dict) and 'range_scope_ns' not in work:
        fields.difference_update(('range_scope_ns', 'range_resolve_ns'))  # Earlier sum/max only.
    workers = row.get('boundary_workers', [1])
    intervals = set(bench.INTERVAL_FIELDS) if 'range_scope_ns' in fields and workers != [1] else set()
    if (path.count('boundary_parse') != 1 or 'boundary_retry' in path
            or not isinstance(workers, list) or len(workers) != 1 or type(workers[0]) is not int or not 1 <= workers[0] <= 4
            or not isinstance(work, dict) or set(work) != fields | intervals
            or any(type(work[k]) is not int or work[k] < 0 for k in fields)
            or work['prefix_count'] != sources.get('prefixes')):
        raise ValueError('invalid boundary parse work')
    reads, prefixes, nested = work['ordered_read_ns'], work['prefix_ns'], work['prefix_read_ns']
    count, compressed = work['prefix_count'], work['prefix_compressed']
    budget = (work['parse_us'] + 1) * 1000
    total, longest, scope, resolve = (work.get(k, 0) for k in bench.RANGE_FIELDS)
    if workers[0] > 1:
        # Requested reads and prefix checks are nested in worker wall times,
        # not additive components of the enclosing main-thread duration.
        if (not 8192 <= sources.get('targets', 0) <= 65536 or not 0 < longest <= budget
                or not longest <= total <= workers[0] * longest or scope + resolve > budget):
            raise ValueError('inconsistent parallel boundary ranges')
        if intervals:
            check_intervals(work, row, workers[0])
        budget = total
    elif total or longest or scope or resolve:
        raise ValueError('unexpected parallel boundary ranges')
    # Only requested deltas consume a prefix. total_in stops at the decoder's
    # input position, which need not include a complete compressed stream.
    if (compressed < count or not count and (compressed or prefixes)
            or nested > min(reads, prefixes)
            or reads + prefixes - nested > budget):
        raise ValueError('inconsistent boundary parse work')


def check_sources(s, row, base_calls):
    fields = set(bench.SCAN_FIELDS)
    if (not isinstance(s, dict) or set(s) not in (fields, fields.union(bench.OFS_FIELDS))
            or any(type(n) is not int or n < 0 for n in s.values())
            or len(row.get('boundary_headers', [])) != 1 or len(row.get('boundary_blob_edges', [])) != 1):
        raise ValueError('incomplete boundary scan sources')
    parsed, edges = row['boundary_headers'][0], row['boundary_blob_edges'][0]
    targets, bases = s['targets'], s['bases']
    extra = parsed - targets
    deltas = s['ofs'] + s['ref']
    borrowed = s['backward'] + s['forward']
    # A base can itself be a later target. Each new base has an incoming
    # delta, and at least one whole blob terminates every successful batch.
    if (not 1 <= targets <= min(parsed, edges) or not extra <= bases <= deltas < parsed
            or not 0 <= deltas - s['prefixes'] <= extra or s['prefixes'] > targets
            or borrowed + s['split'] > bases or bool(base_calls) != (borrowed < bases)):
        raise ValueError('inconsistent boundary scan sources')
    if 'ofs_adjacent' in s:
        adjacent, near, far, missing = (s[k] for k in bench.OFS_FIELDS)
        hits = adjacent + near + far
        requested = hits + missing
        # Each requested OFS consumes one prefix. Incidental bases may
        # have many incoming links, but each needs at least one non-hit.
        if (requested > s['ofs'] or not 0 <= s['prefixes'] - requested <= s['ref']
                or hits > targets - 1 or near + far > max(0, targets - 2) or far > max(0, targets - 9)
                or missing and not extra or hits + extra > deltas):
            raise ValueError('inconsistent requested OFS distances')


def pack_overlap(events, probe):
    # Count each covered byte in exactly one bucket, even across three streams
    # or repeated visits by the same stream. Never combine different packs.
    phases = [name for name, _ in probe.get('fetch_phases_us', [])]
    if [p for p in phases if p in ('walk_objects', 'boundary_parse', 'boundary_retry')] != [
            'walk_objects', 'boundary_parse']:
        raise ValueError('expected one ordinary walk and one boundary scan')
    streams = {key: dict(calls=0, bytes=0) for key in ('walk', 'ordered', 'base')}
    points = collections.defaultdict(list)
    recent = {}
    immediate = alternating = 0
    boundary = None
    for phase, key, value in events:
        if not isinstance(value, str):
            raise ValueError('invalid pack range event')
        if key == 'boundary_pack':
            if phase != 'boundary_parse' or boundary is not None or not re.fullmatch('[0-9a-f]{40}|[0-9a-f]{64}', value):
                raise ValueError('invalid boundary pack')
            boundary = value
            continue
        if key == 'pack_ordered':
            if phase != 'boundary_parse' or boundary is None:
                raise ValueError('ordered read outside boundary pack')
            stream, pack = 'ordered', boundary
        else:
            pack, _, value = value.partition(' ')
            stream = 'walk' if phase == 'walk_objects' else 'base'
            if not re.fullmatch('[0-9a-f]{40}|[0-9a-f]{64}', pack) or (stream == 'base' and pack != boundary):
                raise ValueError('invalid window pack')
        if not re.fullmatch('[0-9]+ [0-9]+', value):
            raise ValueError('invalid pack range')
        start, size = map(int, value.split())
        if not 0 < size <= 65536 or start + size >= 1 << 64:
            raise ValueError('invalid pack range')
        if stream == 'walk':
            # Attribute a repeated byte to the most recent matching read.
            # With A, B, A, only the part of A outside B counts as alternating.
            (left, right), older = recent.get(pack, ((0, 0), (0, 0)))
            stop = start + size
            immediate += max(0, min(stop, right) - max(start, left))
            a, b = max(start, older[0]), min(stop, older[1])
            alternating += max(0, b - a) - max(0, min(b, right) - max(a, left))
            recent[pack] = (start, stop), (left, right)
        streams[stream]['calls'] += 1
        streams[stream]['bytes'] += size
        points[pack].extend(((start, stream, 1), (start + size, stream, -1)))
    scan = streams['ordered']
    if (not scan['calls'] or probe.get('boundary_scan_reads') != [scan['calls']]
            or probe.get('boundary_scan_bytes') != [scan['bytes']]):
        raise ValueError('ordered trace does not match completed scan')
    coverage = collections.Counter()
    for changes in points.values():
        active = collections.Counter()
        last = 0
        for pos, stream, delta in sorted(changes):
            if pos > last and sum(active.values()):
                group = '+'.join(k for k in streams if active[k])
                coverage[group] += pos - last
            active[stream] += delta
            last = pos
    result = dict(streams=streams, coverage=dict(coverage),
                  walk_repeats=dict(immediate=immediate, alternating=alternating))
    if 'scan_sources' in probe:
        check_sources(probe['scan_sources'], probe, streams['base']['calls'])
        result['sources'] = probe['scan_sources']
    return result


def fetch_reads(lines, receiver):
    # A server pack can have the same basename. Count only the receiver's descriptors.
    reads = (line.lstrip() for line in lines if ' pread64(' in line or '<... pread64 resumed>' in line)
    totals = {ext: dict(calls=0, bytes=0, repeated_bytes=0, other_repeated_bytes=0)
              for ext in ('.pack', '.idx')}
    spans = collections.defaultdict(list)
    for path, name, args, ret in file_trace.accesses(reads, receiver):
        file = Path(path)
        if name != 'pread64' or file.parent != Path('.git/objects/pack') or file.suffix not in totals:
            continue
        offset = args.rpartition(',')[2].partition(')')[0].strip()
        if not offset.isdecimal() or not ret.isdecimal():
            raise ValueError('invalid receiver pread64 range')
        start, size = int(offset), int(ret)
        totals[file.suffix]['calls'] += 1
        totals[file.suffix]['bytes'] += size
        spans[file].append((start, start + size))
    # An index promotion starts at zero; bucket and scalar probes do not.
    # Count observed copies, not inferred promotions (a read can be short).
    totals['.pack']['over_4k'] = dict(calls=0, bytes=0, repeated_bytes=0)
    totals['.idx']['prefix_over_64k'] = dict(calls=0, bytes=0, repeated_bytes=0)
    for file, ranges in spans.items():
        part = totals[file.suffix]
        part['repeated_bytes'] += repeated_bytes(ranges)
        pack = file.suffix == '.pack'
        large = part['over_4k' if pack else 'prefix_over_64k']
        scans, other = [], []
        for a, b in ranges:
            qualifies = b - a > 4096 if pack else a == 0 and b > 65536
            (scans if qualifies else other).append((a, b))
        # Total repeats minus the two within-class counts is the intersection
        # of the two unions, even when the same byte is read many times.
        part['other_repeated_bytes'] += repeated_bytes(other)
        large['calls'] += len(scans)
        large['bytes'] += sum(b - a for a, b in scans)
        large['repeated_bytes'] += repeated_bytes(scans)
    return totals


def syscalls(cmd, root):
    log = root / "strace"
    sp.run(
        [
            "strace",
            "-qq",
            "-f",
            "-r",
            "-T",
            *(['-y'] if cmd[1:] == ['fetch', 'origin'] else []),
            "-s",
            "160",
            "-o",
            log,
            "-e",
            "trace=%file,%process,read,pread64,write",
            *cmd,
        ],
        check=True,
    )
    counts = collections.Counter()
    programs = []
    # Per-syscall wall time under ptrace is diagnostic only. Exclude
    # unfinished/resumed pairs from sums; count starts once, across PIDs.
    seconds = collections.Counter()
    links = []
    with log.open(errors="replace") as lines:
        for line in lines:
            match = re.match(r"\s*\d+\s+\d+\.\d+\s+(\w+)\(", line)
            if not match:
                continue
            name = match[1]
            counts[name] += 1
            if duration := re.search(r"<([0-9.]+)>$", line):
                seconds[name] += float(duration[1])
            if name == "execve" and " = -1 " not in line:
                programs.append(line[:320].rstrip())
            if name in ("link", "linkat") and len(links) < 16:
                links.append(line.rstrip())
    if not programs:
        raise ValueError("strace produced no recognized executions")
    result = dict(calls=counts, execs=programs, traced_seconds=seconds, link_examples=links)
    if cmd[1:] == ['fetch', 'origin']:
        with log.open(errors='replace') as lines:
            result['receiver_pread'] = fetch_reads(lines, Path.cwd())
    return result


def operations(size):
    ops = ["clone-local", "clone-ssh"] if size != "go" else []
    if size != "go-200":
        ops.append('fetch-local-much')
        ops.extend(label for label in bench.LABELS if label.startswith(('push-', 'fetch-ssh-')))
    return ops


def profile(args, root):
    bench.environment(root)
    host = bench.machine(args.b)
    repo = bench.fixture(args.size, root, args.cache)
    exe = None if args.smoke else bench.launcher(root)
    if not args.smoke:
        bench.arm_control(host, exe)
    for _, label, _, data, command, save in bench.workloads(repo, root, operations(args.size)):
        restore = save("base")
        push = label.startswith("push-")
        peer = Path.cwd().parent / "receiver"
        for client in (bench.A, args.b):
            cmd = command(client)
            row = dict(op=label, client=client.name, size=args.size, host=host)

            def run(argv, stdin):
                samples = []
                for _ in range(1 if args.smoke else args.starts):
                    restore()
                    if args.smoke:
                        with stdin.open("rb") as f:
                            sp.run(argv, stdin=f, stdout=sp.DEVNULL, check=True)
                    else:
                        samples.append(bench.measure(exe, argv, stdin, 1, False))
                    if push:
                        cases.verify_push(bench.A, args.size + "/" + label + "/plain")
                    elif label.startswith('fetch-'):
                        cases.check_edit(bench.git, label, argv)
                    elif bench.git("-C", "checkout", "rev-parse", "HEAD") != bench.git(
                        "-C", repo, "rev-parse", "HEAD"
                    ):
                        raise ValueError("wrong clone tip")
                return samples

            row["full"] = run(cmd, data)
            if push:
                restore()
                wire, counts = push_wire.capture(cmd, root, bench.A, label)
                cases.verify_push(bench.A, args.size + "/" + label + "/plain")
                row.update(counts)
                server = [bench.A, "receive-pack", peer]
                row["server"] = run(server, wire)
                restore()
                row["server_children"] = events(server, root, wire)
                cases.verify_push(bench.A, args.size + "/" + label + "/plain")
            elif label.startswith('clone-'):
                checkout = Path("checkout")
                row["tracked"] = (
                    len(bench.git("-C", checkout, "ls-files", "-z").split(b"\0")) - 1
                )
                packs = list((repo / ".git/objects/pack").glob("pack-*"))
                row["source_files"] = {p.name: p.stat().st_size for p in packs}
                row["hardlinks"] = [
                    p.name
                    for p in packs
                    if (checkout / ".git/objects/pack" / p.name).exists()
                    and p.samefile(checkout / ".git/objects/pack" / p.name)
                ]
                no_checkout = [*cmd[:-2], "-n", *cmd[-2:]]
                row["no_checkout"] = run(no_checkout, data)
                if label == "clone-local":
                    row["copy_no_checkout"] = run(
                        [*cmd[:-2], "-n", "--no-hardlinks", *cmd[-2:]], data
                    )
                    if not args.smoke:
                        restore()
                        row["no_checkout_trace"] = syscalls(no_checkout, root)
            if label in ('clone-ssh', 'fetch-ssh-much', 'fetch-local-much'):
                receive = no_checkout if label == 'clone-ssh' else cmd
                for threads in (1, 4):
                    row[f'threads_{threads}'] = run([client, '-c', f'pack.threads={threads}', *receive[1:]], data)
            if client == args.b and not push and not args.smoke:
                restore()
                with data.open('rb') as stream:
                    if label.startswith('fetch-'):
                        probe = bench.fetch_probe(cmd, stream, root, row, FORI_TRACE_RECEIVE='1')
                        probe.check_returncode()
                        cases.check_edit(bench.git, label, cmd)
                    else:
                        probe = sp.run(cmd, stdin=stream, stdout=sp.DEVNULL, stderr=sp.PIPE,
                                       env=dict(os.environ, FORI_TRACE_RECEIVE='1'), check=True)
                row['queues'] = [dict((k, int(v)) for k, v in re.findall(r'(\w+)=(\d+)', line))
                                 for line in probe.stderr.decode(errors='replace').splitlines()
                                 if line.startswith('receive: objects=')]
                print(label, 'queues', row['queues'])
                if label == 'fetch-ssh-little':
                    # Per-read events distort the phase clock. Restore and run separately.
                    restore()
                    ranges, detail = [], {}
                    with data.open('rb') as stream:
                        bench.fetch_probe(cmd, stream, root, detail, ranges=ranges).check_returncode()
                    cases.check_edit(bench.git, label, cmd)
                    restore()
                    timed = {}
                    with data.open('rb') as stream:
                        bench.fetch_probe(cmd, stream, root, timed, FORI_TRACE_FETCH_WORK='1').check_returncode()
                    cases.check_edit(bench.git, label, cmd)
                    row['walk_work'] = walk_summary(row, detail, timed)
                    row['pack_overlap'] = pack_overlap(ranges, detail)
                    if 'sources' not in row['pack_overlap']:
                        raise ValueError('missing boundary scan counters')
                    if 'ofs_adjacent' not in row['pack_overlap']['sources']:
                        raise ValueError('missing requested OFS distances')
                    row['parse_work'] = parse_summary(row, timed)
                    print(label, 'boundary parse work', row['parse_work'])
                    print(label, 'walk work', row['walk_work'])
                    print(label, 'pack coverage', row['pack_overlap'])
            if client == bench.A:
                restore()
                if label == 'fetch-ssh-little':
                    old = bench.git('rev-parse', 'refs/remotes/origin/main')
                row["git_children"] = events(cmd, root, data, little=row if label == 'fetch-ssh-little' else None)
                if label == 'fetch-ssh-little':
                    tip = cases.check_edit(bench.git, label, cmd)
                    row['connectivity'] = connectivity(root, old, tip)
                    print(label, 'Git connectivity', row['connectivity'])
                    restore()
                    row['receiver'] = fetch_structure.inspect_git(cmd, data, root, by_pid=not args.smoke)
                    cases.check_edit(bench.git, label, cmd)
                    print(label, 'Git receiver', row['receiver'])
            elif label == 'fetch-ssh-little':
                restore()
                events(cmd, root, data, little=row)
                cases.check_edit(bench.git, label, cmd)
            if not args.smoke:
                restore()
                row.update(syscalls(cmd, root))
            yield row
        restore()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--size", choices=["small", "go", "go-200"], required=True)
    parser.add_argument("--a", type=Path, required=True)
    parser.add_argument("--b", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("profiles"))
    parser.add_argument("--cache", type=Path, default=Path.home() / ".cache/fori-packs")
    parser.add_argument("--starts", type=int, default=5)
    parser.add_argument("--smoke", action="store_true")
    args = parser.parse_args()
    if args.starts < 1:
        parser.error("positive starts required")
    bench.A = args.a.resolve()
    args.b = args.b.resolve()
    args.cache = args.cache.resolve()
    out = args.out.resolve()
    out.mkdir(exist_ok=True, parents=True)
    rows = []
    with tempfile.TemporaryDirectory() as tmp:
        try:
            for row in profile(args, Path(tmp).resolve()):
                rows.append(row)
                (out / f"transfer-{args.size}.json").write_text(
                    json.dumps(rows, indent=2)
                )
                print(
                    row["op"],
                    row["client"],
                    {
                        k: round(statistics.median(s["wall_ns"] for s in v) / 1e6, 3)
                        for k, v in row.items()
                        if k in ("full", "no_checkout", "copy_no_checkout", "server", "threads_1", "threads_4")
                        and v
                    },
                    flush=True,
                )
        finally:
            os.chdir(out)


if __name__ == "__main__":
    main()
