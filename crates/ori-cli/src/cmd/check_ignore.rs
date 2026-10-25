use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git check-ignore [<options>] <pathname>...";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(Some('v'), "verbose", false, "show detailed information"),
    Opt::boolean(Some('q'), "quiet", false, "suppress output"),
    Opt::boolean(None, "stdin", false, "read pathnames from stdin"),
    Opt::new(
        Some('z'),
        None,
        super::options::OptionKind::Boolean,
        false,
        None,
        "separate pathnames with NUL",
    ),
    Opt::boolean(
        Some('n'),
        "non-matching",
        false,
        "show non-matching pathnames",
    ),
    Opt::boolean(None, "no-index", false, "ignore the index"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    super::worktree::check_ignore(parsed)
}
