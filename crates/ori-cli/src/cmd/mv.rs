use ori_core::Result;

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs};

pub(super) const USAGE: &str = "usage: git mv [-v] [-f] [-n] [-k] <source> <destination>";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(Some('f'), "force", false, "force move/rename"),
    Opt::boolean(Some('n'), "dry-run", false, "dry run"),
    Opt::boolean(Some('q'), "quiet", false, "quiet"),
    Opt::boolean(
        Some('v'),
        "verbose",
        false,
        "report the names of the files as they are moved",
    ),
    Opt::new(
        Some('k'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "continue on errors",
    ),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    super::worktree::mv(parsed)
}
