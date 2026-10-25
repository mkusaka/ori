use ori_core::Error;

/// Reference `git <command> -h` output from the pinned Git 2.56.0 binary.
/// Usage text is data, not an implementation dependency: ori never invokes Git.
const HELP: &[(&str, i32, bool, &str)] = &[
    ("add", 0, false, include_str!("help/add.txt")),
    ("branch", 0, false, include_str!("help/branch.txt")),
    ("bundle", 0, false, include_str!("help/bundle.txt")),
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
    ("clone", 0, false, include_str!("help/clone.txt")),
    ("commit", 0, false, include_str!("help/commit.txt")),
    (
        "commit-tree",
        0,
        false,
        include_str!("help/commit-tree.txt"),
    ),
    ("config", 0, false, include_str!("help/config.txt")),
    ("describe", 0, false, include_str!("help/describe.txt")),
    ("diff", 0, false, include_str!("help/diff.txt")),
    ("diff-files", 0, false, include_str!("help/diff-files.txt")),
    ("diff-index", 0, false, include_str!("help/diff-index.txt")),
    ("diff-tree", 0, false, include_str!("help/diff-tree.txt")),
    ("fetch", 0, false, include_str!("help/fetch.txt")),
    ("fetch-pack", 0, false, include_str!("help/fetch-pack.txt")),
    (
        "for-each-ref",
        0,
        false,
        include_str!("help/for-each-ref.txt"),
    ),
    (
        "hash-object",
        0,
        false,
        include_str!("help/hash-object.txt"),
    ),
    ("init", 0, false, include_str!("help/init.txt")),
    ("log", 0, false, include_str!("help/log.txt")),
    ("ls-files", 0, false, include_str!("help/ls-files.txt")),
    ("ls-remote", 0, false, include_str!("help/ls-remote.txt")),
    ("ls-tree", 0, false, include_str!("help/ls-tree.txt")),
    ("merge-base", 0, false, include_str!("help/merge-base.txt")),
    ("mktag", 0, false, include_str!("help/mktag.txt")),
    ("mktree", 0, false, include_str!("help/mktree.txt")),
    ("mv", 0, false, include_str!("help/mv.txt")),
    ("name-rev", 0, false, include_str!("help/name-rev.txt")),
    ("pack-refs", 0, false, include_str!("help/pack-refs.txt")),
    ("pull", 0, false, include_str!("help/pull.txt")),
    ("push", 0, false, include_str!("help/push.txt")),
    ("read-tree", 0, false, include_str!("help/read-tree.txt")),
    (
        "receive-pack",
        0,
        false,
        include_str!("help/receive-pack.txt"),
    ),
    ("reflog", 0, false, include_str!("help/reflog.txt")),
    ("refs", 0, false, include_str!("help/refs.txt")),
    ("remote", 0, false, include_str!("help/remote.txt")),
    ("reset", 0, false, include_str!("help/reset.txt")),
    ("restore", 0, false, include_str!("help/restore.txt")),
    ("rev-list", 0, false, include_str!("help/rev-list.txt")),
    ("rev-parse", 0, false, include_str!("help/rev-parse.txt")),
    ("rm", 0, false, include_str!("help/rm.txt")),
    ("send-pack", 0, false, include_str!("help/send-pack.txt")),
    ("show", 0, false, include_str!("help/show.txt")),
    ("show-ref", 0, false, include_str!("help/show-ref.txt")),
    (
        "sparse-checkout",
        0,
        false,
        include_str!("help/sparse-checkout.txt"),
    ),
    ("status", 0, false, include_str!("help/status.txt")),
    ("switch", 0, false, include_str!("help/switch.txt")),
    (
        "symbolic-ref",
        0,
        false,
        include_str!("help/symbolic-ref.txt"),
    ),
    ("tag", 0, false, include_str!("help/tag.txt")),
    (
        "update-index",
        0,
        false,
        include_str!("help/update-index.txt"),
    ),
    ("update-ref", 0, false, include_str!("help/update-ref.txt")),
    (
        "upload-archive",
        0,
        false,
        include_str!("help/upload-archive.txt"),
    ),
    (
        "upload-pack",
        0,
        false,
        include_str!("help/upload-pack.txt"),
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
