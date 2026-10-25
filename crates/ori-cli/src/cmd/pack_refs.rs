use ori_core::repo::Repository;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParseFlags, ParsedArgs, parse_declarative};

pub(super) const USAGE: &str = "usage: git pack-refs [--all] [--no-prune] [--auto]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(None, "all", false, "pack all refs"),
    Opt::boolean(None, "prune", true, "prune loose refs after packing"),
    Opt::boolean(
        None,
        "auto",
        false,
        "pack refs according to repository state",
    ),
    Opt::string_list(
        None,
        "include",
        "pattern",
        false,
        "include refs matching pattern",
    ),
    Opt::string_list(
        None,
        "exclude",
        "pattern",
        false,
        "exclude refs matching pattern",
    ),
    Opt::boolean(Some('h'), "help", false, "show the help"),
];

pub(super) fn run_args(args: &[std::ffi::OsString]) -> Result<()> {
    let parsed = parse_declarative(args, OPTIONS, USAGE, ParseFlags::empty())?;
    run(parsed)
}

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    if !parsed.values("include").is_empty() || !parsed.values("exclude").is_empty() {
        return Err(Error::fatal(
            "include/exclude pattern filtering is not supported",
        ));
    }
    let all = parsed.is_set("all");
    let no_prune = !parsed.boolean("prune").unwrap_or(true);
    Repository::discover()?.pack_refs(all, no_prune)
}
