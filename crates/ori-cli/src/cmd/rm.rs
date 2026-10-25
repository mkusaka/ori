use ori_core::Result;

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs};

pub(super) const USAGE: &str = "usage: git rm [-f | --force] [-n] [-r] [--cached] [--ignore-unmatch] [--quiet] [--] <pathspec>...";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(Some('f'), "force", false, "override the up-to-date check"),
    Opt::boolean(Some('n'), "dry-run", false, "dry run"),
    Opt::new(
        Some('r'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "allow recursive removal",
    ),
    Opt::boolean(None, "cached", false, "only remove from the index"),
    Opt::boolean(
        None,
        "ignore-unmatch",
        false,
        "exit with zero even if nothing matched",
    ),
    Opt::boolean(Some('q'), "quiet", false, "suppress feedback messages"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    super::worktree::rm(parsed)
}
