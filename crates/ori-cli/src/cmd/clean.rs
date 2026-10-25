use ori_core::Result;

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs};

pub(super) const USAGE: &str =
    "usage: git clean [-d] [-f] [-n] [-q] [-x | -X] [--] [<pathspec>...]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::new(
        Some('d'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "remove untracked directories",
    ),
    Opt::count(Some('f'), "force", false, "force removal"),
    Opt::boolean(Some('n'), "dry-run", false, "dry run"),
    Opt::boolean(Some('q'), "quiet", false, "be quiet"),
    Opt::new(
        Some('x'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "remove ignored files as well",
    ),
    Opt::new(
        Some('X'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "remove only ignored files",
    ),
    Opt::string_list(
        Some('e'),
        "exclude",
        "pattern",
        false,
        "add an ignore pattern",
    ),
    Opt::boolean(Some('i'), "interactive", false, "interactive mode"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    super::worktree::clean(parsed)
}
