use ori_core::Result;

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs};

pub(super) const USAGE: &str = "usage: git ls-files [<options>] [<file>...]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(Some('c'), "cached", false, "show cached files"),
    Opt::boolean(Some('d'), "deleted", false, "show deleted files"),
    Opt::boolean(Some('m'), "modified", false, "show modified files"),
    Opt::boolean(Some('o'), "others", false, "show other files"),
    Opt::boolean(Some('i'), "ignored", false, "show ignored files"),
    Opt::boolean(
        Some('s'),
        "stage",
        false,
        "show staged contents' mode bits and object name",
    ),
    Opt::boolean(
        Some('u'),
        "unmerged",
        false,
        "show unmerged files in the index",
    ),
    Opt::boolean(
        Some('k'),
        "killed",
        false,
        "show files on the filesystem that need to be removed",
    ),
    Opt::boolean(
        Some('t'),
        "tag",
        false,
        "identify the file status with tags",
    ),
    Opt::boolean(
        Some('v'),
        "verbose",
        false,
        "show object name and file size",
    ),
    Opt::new(
        Some('f'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "show tags for cached files",
    ),
    Opt::new(
        Some('z'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "terminate entries with NUL",
    ),
    Opt::boolean(
        None,
        "error-unmatch",
        false,
        "if any requested file does not exist, return an error",
    ),
    Opt::boolean(
        None,
        "full-name",
        false,
        "make the output relative to the project top directory",
    ),
    Opt::boolean(None, "debug", false, "show debugging information"),
    Opt::boolean(None, "directory", false, "show directories"),
    Opt::boolean(
        None,
        "no-empty-directory",
        false,
        "do not show empty directories",
    ),
    Opt::boolean(None, "deduplicate", false, "suppress duplicate entries"),
    Opt::boolean(
        None,
        "exclude-standard",
        false,
        "add the standard git exclusions",
    ),
    Opt::boolean(None, "eol", false, "show end-of-line attributes"),
    Opt::boolean(None, "sparse", false, "show sparse directories"),
    Opt::string(None, "format", "format", false, "format the output"),
    Opt::string_list(
        Some('x'),
        "exclude",
        "pattern",
        false,
        "skip files matching pattern",
    ),
    Opt::string_list(
        Some('X'),
        "exclude-from",
        "file",
        false,
        "exclude patterns from file",
    ),
    Opt::string_list(
        None,
        "exclude-per-directory",
        "file",
        false,
        "read additional exclude patterns from file",
    ),
    Opt::optional(
        None,
        "abbrev",
        "n",
        false,
        "use <n> digits to display object names",
    ),
    Opt::string(
        None,
        "with-tree",
        "tree-ish",
        false,
        "pretend that paths removed since tree-ish are still present",
    ),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    super::worktree::ls_files(parsed)
}
