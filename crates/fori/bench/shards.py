"""Emit only nonempty shards. No user-supplied string reaches a shell command."""

import argparse
import json
import os
import bench
import file_trace


def panel(label):
    if label == "add-sparse":
        return "original"
    if label in bench.cases.PARALLEL:
        return "parallel"
    if label.startswith("worktree-"):
        return "linked"
    if label.startswith("clone-"):
        return "clone"
    # Share the transfer panel to stay below the hosted matrix limit.
    if label.startswith(("fetch-", "push-")):
        return "fetch"
    if (
        label.startswith("switch-")
        or label in bench.cases.JOIN
        or label
        in (
            "cherry-pick-packed",
            "revert",
            "commit-a",
            "restore",
            "reset",
            "stash",
        )
    ):
        return "edits"
    if label in ("pack-objects", "grep", "blame"):
        return "contents"
    if label in [op[1] for op in bench.cases.EXTRA]:
        return "read"
    return "original"


def kernel_panel(group, name):
    # On case-sensitive APFS the edit panel alone exceeded the job limit.
    # Keep the expensive whole-tree passes separate without reducing pairs.
    if group == "edits":
        if name == "stash":
            return "stash"
        if name.startswith("switch-"):
            return "switch"
    if group == "original":
        if name.startswith("status-"):
            return "status"
        if name.startswith("add-"):
            return "add"
        if name == "pack":
            return "pack"
    return group


def compact(rows):
    # Reuse one build and checkout across related panels. Keep the long
    # kernel writes and large transfers independent for the 25-minute cap.
    groups = {}
    for row in rows:
        size = row["size"]
        group = row["id"].removesuffix("-" + size)
        if size == "small":
            group = "network" if group in ("fetch", "clone") else "local"
        elif size == "go":
            if group in ("original", "read", "contents"):
                group = "local"
            elif group == "linked":
                group = "edits"
        elif size == "linux" and group in ("original", "read", "contents"):
            group = "local"
        groups.setdefault((group, size), []).append(row["ops"])
    return [
        dict(id=group + "-" + size, size=size, ops=" ".join(names))
        for (group, size), names in groups.items()
    ]


def format_panels():
    # Public packs are SHA-1. Keep formats in independent synthetic panels.
    return [
        dict(
            id=f"{algo}-{refs}-small",
            size="small",
            ops="head status-clean staged batch reset add-sparse cherry-pick-packed revert",
            algo=algo,
            refs=refs,
        )
        for algo in ("sha1", "sha256")
        for refs in ("files", "reftable")
    ]


def hour(all_groups=False):
    if all_groups:
        return [
            dict(id='hour-' + name, size=size, ops=ops, hour=True, algo='sha1', refs='files')
            for name, size, ops in [
                ('linux', 'linux', 'head branch tag show-ref config-get for-each-ref log-20 log log-path rev-list-count show staged'),
                ('go', 'go', 'head status-clean status-untracked staged add-all commit-a stash switch-far worktree-list'),
                ('network', 'go', 'fetch-ssh-little fetch-ssh-much clone-ssh'),
                ('upkeep', 'small', 'upkeep'),
            ]
        ]
    return [
        dict(id='hour-' + size, size=size, ops=ops, hour=True, algo='sha1', refs='files')
        for size, ops in [
            ('linux', 'log log-path rev-list-count show staged'),
            ('go', 'status-clean commit-a switch-far fetch-ssh-little clone-ssh'),
        ]
    ]


def hour_groups():
    # Keep the ten-row hour and its historical comparisons unchanged.
    linked = ' '.join(label for group, label, *_ in bench.OPS if group == 'Worktrees')
    return [
        dict(id='hour-' + name, size='small', ops=ops, hour=True, algo='sha1', refs='files')
        for name, ops in [('worktrees', linked), ('upkeep', 'upkeep')]
    ]


def design(batch, algo, refs):
    if algo not in ('sha1', 'sha256') or refs not in ('files', 'reftable'):
        raise ValueError('invalid storage')
    rows = []
    for row in compact(plan('bench', '')):
        network = row['id'].startswith(('clone-', 'fetch-', 'network-'))
        if batch == ('net' if network else 'local'):
            rows.append(row)
            if network:
                paced = [op for op in row['ops'].split() if '-ssh' in op]
                rows.append(dict(row, id='paced-' + row['id'], ops=' '.join(paced), paced=True))
    if batch == 'upkeep':
        rows = [dict(id='upkeep-' + size, size=size, ops='upkeep') for size in ('small', 'go', 'linux')]
    if batch in ('local', 'many'):
        rows.append(dict(id='many', size='many', ops='many'))
    if not rows or len(rows) * 10 > 256:
        raise ValueError('invalid DESIGN batch')
    return [dict(row, algo=algo, refs=refs) for row in rows]


def runners(ref):
    linux, mac = "ubuntu-24.04-arm", "macos-26"
    schedules = {linux: [20] * 5, mac: [20] * 5}
    if ref.startswith('fori-ci/bench-hour-perf13-'):
        schedules = {linux: [20, 20], mac: [20, 20]}
    elif ref.startswith("fori-ci/ops-compact-status-"):
        # Preserve 100 pairs and balance which binary starts each pair.
        # Fewer independent hosts: report intervals, not an acceptance test.
        schedules = {linux: [34, 34, 32], mac: [50, 50]}
    elif ref.startswith("fori-ci/bench-apfs-"):
        schedules = {mac: [20]}
    return [
        dict(os=os_name, job=i, pairs=pairs)
        for os_name, counts in schedules.items()
        for i, pairs in enumerate(counts, 1)
    ]


def count_batches(rows, selected):
    # Keep the two long panels independent. Pair shorter panels by measured
    # comparison and upload time in integrated checks 21–24.
    groups = (('fetch',), ('parallel',), ('clone', 'read', 'linked'), ('edits', 'original', 'contents'))
    panels = {row['id']: row for row in rows}
    expected = {name + '-both' for group in groups for name in group}
    if selected.strip() or panels.keys() != expected or len(panels) != len(rows):
        return [[row] for row in rows]
    return [[panels[name + '-both'] for name in group] for group in groups]


def plan(mode, text):
    allowed = file_trace.SHORT if mode == "strace" else bench.LABELS
    labels = text.replace(",", " ").split() or allowed
    unknown = set(labels) - set(allowed)
    if unknown:
        raise ValueError("unknown operations: " + ", ".join(sorted(unknown)))
    groups = {}
    for name in dict.fromkeys(labels):
        group = panel(name)
        if mode == "strace":
            sizes = ["small", "linux"]
            group = "strace"
        elif mode == "bench":
            # 20 kernel checkouts exceed runner disk; transfer and checkout
            # panels use the synthetic and Go fixtures instead.
            sizes = ["small", "go", "linux"]
            if group == "parallel" or name in (
                "add-thousand-new", "cherry-pick-packed", "revert"
            ):
                sizes = ["small"]
            elif name in bench.cases.LIMITED_CLONES:
                sizes = ["small", "go-200"]
            elif group == "clone":
                sizes = ["small", "go", "go-200"]
            elif group in ("linked", "fetch"):
                sizes = ["small", "go"]
            elif name == "pack":
                sizes = ["go", "linux"]
        else:
            sizes = ["both"]
        for size in sizes:
            shard = kernel_panel(group, name) if size == "linux" else group
            groups.setdefault((shard, size), []).append(name)
    rows = [
        dict(id=group + "-" + size, size=size, ops=" ".join(names))
        for (group, size), names in groups.items()
    ]
    if mode == "counts" and not text.strip():
        # Longest first on four runners. Seconds exclude setup in check-integrated-13.
        seconds = {"fetch": 213, "clone": 172, "edits": 127, "parallel": 114,
                   "original": 105, "read": 70, "linked": 46, "contents": 23}
        rows.sort(key=lambda row: -seconds.get(row["id"].removesuffix("-both"), 0))
    return rows


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("mode", choices=["bench", "counts", "profile", "strace"])
    parser.add_argument("--runners", action="store_true")
    parser.add_argument("--count-batches", action="store_true")
    args = parser.parse_args()
    selected = os.getenv("OPS", "")
    selection = bench.HERE / "select.txt"
    if not selected and selection.exists() and os.getenv("GITHUB_REF_NAME") != "main":
        selected = selection.read_text()
    ref = os.getenv("GITHUB_REF_NAME", "")
    if args.mode == 'bench' and ref.startswith('fori-ci/bench-age-'):
        rows = [dict(id='age-' + size, size=size, ops='status-clean') for size in ('small', 'go')]
    elif args.mode == 'bench' and ref.startswith('fori-ci/bench-push-'):
        rows = plan('bench', 'push-local-uptodate push-ssh-uptodate push-local-one push-ssh-one '
                             'fetch-local-none fetch-ssh-none')
    elif args.mode == 'bench' and ref.startswith('fori-ci/bench-groups-hour-'):
        rows = hour_groups()
    elif args.mode == 'bench' and ref.startswith('fori-ci/bench-hour-perf13-'):
        rows = hour(all_groups=True)
    elif args.mode == 'bench' and (selected.strip() == 'hour' or ref.startswith('fori-ci/bench-hour-')):
        ref = 'fori-ci/bench-hour-'
        rows = hour()
    else:
        rows = plan(args.mode, selected)
    if args.mode == "bench" and ref.startswith(
        ("fori-ci/bench-compact-", "fori-ci/ops-compact-")
    ):
        rows = compact(rows)
    if args.mode == "bench" and ref.startswith("fori-ci/bench-formats-"):
        if selected.strip():
            parser.error("format panels require the fixed small selection")
        rows = format_panels()
    if args.mode == 'bench' and ref.startswith('fori-ci/bench-design-'):
        batch, algo, refs, _ = ref.removeprefix('fori-ci/bench-design-').split('-', 3)
        rows = design(batch, algo, refs)
    if args.mode == "bench" and ref.startswith("fori-ci/bench-apfs-"):
        rows = [row for row in rows if row["size"] == "linux"]
        if not rows:
            parser.error("APFS check requires operations with a Linux kernel fixture")
    print("shards=" + json.dumps(rows, separators=(",", ":")))
    if args.count_batches:
        if args.mode != 'counts':
            parser.error('--count-batches requires counts')
        matrix = {'include': [{'panels': group} for group in count_batches(rows, selected)]}
        print('batches=' + json.dumps(matrix, separators=(',', ':')))
    if args.runners:
        replicas = runners(ref)
        print("runners=" + json.dumps(replicas, separators=(",", ":")))
        for key, system in [('linux', 'ubuntu-24.04-arm'), ('macos', 'macos-26')]:
            selected = [replica for replica in replicas if replica['os'] == system]
            if selected:
                print(key + '=' + json.dumps(selected, separators=(',', ':')))
