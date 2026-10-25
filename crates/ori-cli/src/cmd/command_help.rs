use ori_core::Error;

/// Reference `git <command> -h` output from the pinned Git 2.56.0 binary.
/// Usage text is data, not an implementation dependency: ori never invokes Git.
const HELP: &[(&str, i32, bool, &str)] = &[
    ("add", 0, false, include_str!("help/add.txt")),
    ("branch", 0, false, include_str!("help/branch.txt")),
    ("cat-file", 0, false, include_str!("help/cat-file.txt")),
    ("check-attr", 0, false, include_str!("help/check-attr.txt")),
    (
        "check-ignore",
        0,
        false,
        include_str!("help/check-ignore.txt"),
    ),
    (
        "check-ref-format",
        0,
        false,
        include_str!("help/check-ref-format.txt"),
    ),
    ("checkout", 0, false, include_str!("help/checkout.txt")),
    (
        "checkout-index",
        0,
        false,
        include_str!("help/checkout-index.txt"),
    ),
    ("clean", 0, false, include_str!("help/clean.txt")),
    ("commit", 0, false, include_str!("help/commit.txt")),
    (
        "commit-graph",
        0,
        false,
        include_str!("help/commit-graph.txt"),
    ),
    (
        "commit-tree",
        0,
        false,
        include_str!("help/commit-tree.txt"),
    ),
    ("config", 0, false, include_str!("help/config.txt")),
    (
        "count-objects",
        0,
        false,
        include_str!("help/count-objects.txt"),
    ),
    ("describe", 0, false, include_str!("help/describe.txt")),
    ("diff", 0, false, include_str!("help/diff.txt")),
    ("diff-files", 0, false, include_str!("help/diff-files.txt")),
    ("diff-index", 0, false, include_str!("help/diff-index.txt")),
    ("diff-tree", 0, false, include_str!("help/diff-tree.txt")),
    (
        "for-each-ref",
        0,
        false,
        include_str!("help/for-each-ref.txt"),
    ),
    ("fsck", 0, false, include_str!("help/fsck.txt")),
    ("gc", 0, false, include_str!("help/gc.txt")),
    (
        "hash-object",
        0,
        false,
        include_str!("help/hash-object.txt"),
    ),
    ("index-pack", 0, false, include_str!("help/index-pack.txt")),
    ("init", 0, false, include_str!("help/init.txt")),
    ("log", 0, false, include_str!("help/log.txt")),
    ("ls-files", 0, false, include_str!("help/ls-files.txt")),
    ("ls-tree", 0, false, include_str!("help/ls-tree.txt")),
    (
        "maintenance",
        0,
        false,
        include_str!("help/maintenance.txt"),
    ),
    ("merge-base", 0, false, include_str!("help/merge-base.txt")),
    ("mktag", 0, false, include_str!("help/mktag.txt")),
    ("mktree", 0, false, include_str!("help/mktree.txt")),
    (
        "multi-pack-index",
        0,
        false,
        include_str!("help/multi-pack-index.txt"),
    ),
    ("mv", 0, false, include_str!("help/mv.txt")),
    ("name-rev", 0, false, include_str!("help/name-rev.txt")),
    (
        "pack-objects",
        0,
        false,
        include_str!("help/pack-objects.txt"),
    ),
    ("pack-refs", 0, false, include_str!("help/pack-refs.txt")),
    ("prune", 0, false, include_str!("help/prune.txt")),
    (
        "prune-packed",
        0,
        false,
        include_str!("help/prune-packed.txt"),
    ),
    ("read-tree", 0, false, include_str!("help/read-tree.txt")),
    ("reflog", 0, false, include_str!("help/reflog.txt")),
    ("refs", 0, false, include_str!("help/refs.txt")),
    ("repack", 0, false, include_str!("help/repack.txt")),
    ("reset", 0, false, include_str!("help/reset.txt")),
    ("restore", 0, false, include_str!("help/restore.txt")),
    ("rev-list", 0, false, include_str!("help/rev-list.txt")),
    ("rev-parse", 0, false, include_str!("help/rev-parse.txt")),
    ("rm", 0, false, include_str!("help/rm.txt")),
    ("show", 0, false, include_str!("help/show.txt")),
    ("show-index", 0, false, include_str!("help/show-index.txt")),
    ("show-ref", 0, false, include_str!("help/show-ref.txt")),
    (
        "sparse-checkout",
        0,
        false,
        include_str!("help/sparse-checkout.txt"),
    ),
    ("status", 0, false, include_str!("help/status.txt")),
    ("submodule", 0, false, include_str!("help/submodule.txt")),
    ("switch", 0, false, include_str!("help/switch.txt")),
    (
        "symbolic-ref",
        0,
        false,
        include_str!("help/symbolic-ref.txt"),
    ),
    ("tag", 0, false, include_str!("help/tag.txt")),
    (
        "unpack-objects",
        0,
        false,
        include_str!("help/unpack-objects.txt"),
    ),
    (
        "update-index",
        0,
        false,
        include_str!("help/update-index.txt"),
    ),
    ("update-ref", 0, false, include_str!("help/update-ref.txt")),
    (
        "verify-pack",
        0,
        false,
        include_str!("help/verify-pack.txt"),
    ),
    ("worktree", 0, false, include_str!("help/worktree.txt")),
    ("write-tree", 0, false, include_str!("help/write-tree.txt")),
];

pub(super) fn error(command: &str) -> Option<Error> {
    let (_, code, stderr, text) = HELP.iter().find(|(name, ..)| *name == command)?;
    if *stderr {
        Some(Error::Exit(*code, (*text).to_owned()))
    } else {
        Some(Error::Output(*code, (*text).to_owned()))
    }
}
