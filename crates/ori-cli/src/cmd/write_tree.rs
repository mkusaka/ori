use ori_core::Result;

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git write-tree [--missing-ok] [--prefix=<prefix>/]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(None, "missing-ok", false, "allow missing objects"),
    Opt::string(
        None,
        "prefix",
        "prefix",
        false,
        "write a tree for the given prefix",
    ),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    super::worktree::write_tree(parsed)
}
