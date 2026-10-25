use ori_core::Result;

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs};

pub(super) const USAGE: &str = "usage: git update-index [--add] [--remove | --force-remove] [--refresh] [--ignore-missing] [--cacheinfo <mode>,<object>,<path>] [--chmod=(+|-)x] [--[no-]assume-unchanged] [--[no-]skip-worktree] [--info-only] [--index-info] [-z] [--stdin] [--index-version <n>] [--show-index-version] [--split-index] [--] [<file>...]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(None, "add", false, "add the specified files to the index"),
    Opt::boolean(
        None,
        "remove",
        false,
        "remove the specified files from the index",
    ),
    Opt::boolean(
        None,
        "force-remove",
        false,
        "remove files from the index even when present",
    ),
    Opt::boolean(None, "refresh", false, "refresh the index"),
    Opt::boolean(
        None,
        "really-refresh",
        false,
        "like --refresh, but ignore stat-cache assumptions",
    ),
    Opt::boolean(None, "ignore-missing", false, "ignore missing files"),
    Opt::string_list(
        None,
        "cacheinfo",
        "mode,object,path",
        false,
        "add an object to the index",
    ),
    Opt::string_list(
        None,
        "chmod",
        "(+|-)x",
        false,
        "override the executable bit of the listed files",
    ),
    Opt::boolean(None, "assume-unchanged", true, "mark files as unchanged"),
    Opt::boolean(
        None,
        "skip-worktree",
        true,
        "mark files as unchanged in the working tree",
    ),
    Opt::boolean(
        None,
        "index-info",
        false,
        "add or remove entries from the index information",
    ),
    Opt::boolean(None, "stdin", false, "read path names from stdin"),
    Opt::new(
        Some('z'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "with --stdin, path names are separated with NUL character",
    ),
    Opt::boolean(
        None,
        "info-only",
        false,
        "do not write objects into the object database",
    ),
    Opt::integer(
        None,
        "index-version",
        "n",
        false,
        "write the index in this version",
    ),
    Opt::boolean(
        None,
        "show-index-version",
        false,
        "report the index version",
    ),
    Opt::boolean(
        None,
        "split-index",
        true,
        "split the index into shared index and link file",
    ),
    Opt::boolean(
        None,
        "ignore-submodules",
        false,
        "ignore changes to submodules",
    ),
    Opt::boolean(
        None,
        "ignore-skip-worktree-entries",
        true,
        "do not touch skip-worktree entries",
    ),
    Opt::boolean(
        None,
        "fsmonitor-valid",
        true,
        "mark files as fsmonitor valid",
    ),
    Opt::boolean(None, "again", false, "refresh the index after adding files"),
    Opt::boolean(
        Some('g'),
        "unresolve",
        false,
        "repopulate the stat information",
    ),
    Opt::boolean(Some('v'), "verbose", false, "report actions"),
    Opt::boolean(Some('q'), "quiet", false, "be quiet"),
    Opt::boolean(None, "unmerged", false, "refresh the index"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    super::worktree::update_index(parsed)
}
