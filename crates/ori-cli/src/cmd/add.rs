use ori_core::Result;

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git add [--verbose | -v] [--dry-run | -n] [--force | -f] [--all | -A | --update | -u] [--intent-to-add | -N] [--ignore-errors] [--ignore-missing] [--renormalize] [--refresh] [--chmod=(+|-)x] [--] <pathspec>...";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(
        Some('A'),
        "all",
        true,
        "add changes from all tracked and untracked files",
    ),
    Opt::boolean(Some('u'), "update", false, "update tracked files"),
    Opt::boolean(
        Some('N'),
        "intent-to-add",
        false,
        "record only the fact that the path will be added later",
    ),
    Opt::boolean(
        Some('f'),
        "force",
        false,
        "allow adding otherwise ignored files",
    ),
    Opt::boolean(Some('n'), "dry-run", false, "dry run"),
    Opt::boolean(
        None,
        "ignore-missing",
        false,
        "check if any given files would be ignored",
    ),
    Opt::boolean(None, "refresh", false, "don't add, only refresh the index"),
    Opt::boolean(Some('v'), "verbose", false, "be verbose"),
    Opt::boolean(
        None,
        "ignore-errors",
        false,
        "just skip files which cannot be added",
    ),
    Opt::boolean(None, "renormalize", false, "renormalize tracked files"),
    Opt::boolean(
        None,
        "ignore-removal",
        false,
        "ignore paths removed from the working tree",
    ),
    Opt::string(
        None,
        "chmod",
        "+x|-x",
        false,
        "override the executable bit of the listed files",
    ),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    super::worktree::add(parsed)
}
