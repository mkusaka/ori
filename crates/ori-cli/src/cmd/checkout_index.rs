use ori_core::Result;

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs};

pub(super) const USAGE: &str = "usage: git checkout-index [<options>] [--] [<file>...]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(Some('a'), "all", false, "check out all files in the index"),
    Opt::boolean(
        Some('f'),
        "force",
        false,
        "force overwrite of existing files",
    ),
    Opt::boolean(
        Some('u'),
        "index",
        false,
        "update stat information in the index file",
    ),
    Opt::boolean(Some('q'), "quiet", false, "be quiet"),
    Opt::boolean(Some('n'), "no-create", false, "don't create new files"),
    Opt::boolean(None, "stdin", false, "read file names from stdin"),
    Opt::new(
        Some('z'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "separate paths with NUL character",
    ),
    Opt::boolean(
        None,
        "ignore-skip-worktree-bits",
        false,
        "do not skip files with skip-worktree set",
    ),
    Opt::string(
        None,
        "prefix",
        "string",
        false,
        "when creating files, prepend prefix",
    ),
    Opt::string(None, "stage", "stage", false, "copy out the stage given"),
    Opt::boolean(None, "temp", false, "write to temporary files"),
    Opt::boolean(None, "no-temp", false, "don't use temporary files"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    super::worktree::checkout_index(parsed)
}
