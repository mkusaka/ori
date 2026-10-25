use ori_core::Result;

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs};

pub(super) const USAGE: &str = "usage: git read-tree [(-m [--trivial] [--aggressive] | --reset | --prefix=<prefix>) [-u | -i]] [--empty | <tree-ish>...]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::new(
        Some('m'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "perform a merge",
    ),
    Opt::boolean(None, "reset", false, "reset index entries"),
    Opt::new(
        Some('u'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "update the working tree",
    ),
    Opt::new(
        Some('i'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "read from index only",
    ),
    Opt::boolean(None, "empty", false, "read an empty tree"),
    Opt::string(
        None,
        "prefix",
        "prefix",
        false,
        "keep current index and add entries under prefix",
    ),
    Opt::boolean(None, "trivial", false, "3-way merge only if trivial"),
    Opt::boolean(None, "aggressive", false, "try harder to resolve conflicts"),
    Opt::boolean(Some('q'), "quiet", false, "quiet"),
    Opt::boolean(
        Some('n'),
        "dry-run",
        false,
        "don't update the index or working tree",
    ),
    Opt::boolean(Some('v'), "verbose", false, "show the commands being run"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    super::worktree::read_tree(parsed)
}
