"""Emit only nonempty shards. No user-supplied string reaches a shell command."""

import argparse
import json
import os
import bench
import file_trace


def panel(label):
    if label == "status-20":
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
            if group == "parallel" or name == "add-thousand-new":
                sizes = ["small"]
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
    return [
        dict(id=group + "-" + size, size=size, ops=" ".join(names))
        for (group, size), names in groups.items()
    ]


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("mode", choices=["bench", "counts", "profile", "strace"])
    args = parser.parse_args()
    selected = os.getenv("OPS", "")
    selection = bench.HERE / "select.txt"
    if not selected and selection.exists() and os.getenv("GITHUB_REF_NAME") != "main":
        selected = selection.read_text()
    rows = plan(args.mode, selected)
    ref = os.getenv("GITHUB_REF_NAME", "")
    if args.mode == "bench" and ref.startswith(
        ("fori-ci/bench-compact-", "fori-ci/ops-compact-")
    ):
        rows = compact(rows)
    if args.mode == "bench" and ref.startswith("fori-ci/bench-apfs-"):
        rows = [row for row in rows if row["size"] == "linux"]
        if not rows:
            parser.error("APFS check requires operations with a Linux kernel fixture")
    print("shards=" + json.dumps(rows, separators=(",", ":")))
