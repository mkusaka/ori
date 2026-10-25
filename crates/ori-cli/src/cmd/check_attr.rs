use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str =
    "usage: git check-attr [-a | --all] [--stdin] [--] <attr>... <pathname>...";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(Some('a'), "all", false, "list all attributes"),
    Opt::boolean(None, "stdin", false, "read file names from stdin"),
    Opt::new(
        Some('z'),
        None,
        super::options::OptionKind::Boolean,
        false,
        None,
        "input paths are terminated by a NUL character",
    ),
    Opt::boolean(None, "cached", false, "use only cached attributes"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    super::worktree::check_attr(parsed)
}
