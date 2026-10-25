use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

use ori_core::merge_file::{ConflictStyle, Favor, MergeOptions, merge_file};
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git merge-file [<options>] <current> <base> <other>";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(
        Some('p'),
        "stdout",
        false,
        "send results to standard output",
    ),
    Opt::boolean(None, "ours", false, "favor changes from the current branch"),
    Opt::boolean(None, "theirs", false, "favor changes from the other branch"),
    Opt::boolean(None, "union", false, "combine changes from both sides"),
    Opt::boolean(None, "diff3", false, "show conflicts in diff3 format"),
    Opt::boolean(None, "zdiff3", false, "show conflicts in zdiff3 format"),
    Opt::boolean(Some('q'), "quiet", false, "do not warn about conflicts"),
    Opt::string_list(
        Some('L'),
        "label",
        "label",
        false,
        "use this label in conflict markers",
    ),
    Opt::integer(
        None,
        "marker-size",
        "size",
        false,
        "set the conflict marker size",
    ),
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
];

pub fn run(args: ParsedArgs) -> Result<()> {
    if args.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    if args.arguments.len() != 3 {
        return Err(Error::Usage(format!("{USAGE}\n")));
    }
    let paths = args.arguments.iter().map(PathBuf::from).collect::<Vec<_>>();
    let ours = fs::read(&paths[0])?;
    let base = fs::read(&paths[1])?;
    let theirs = fs::read(&paths[2])?;
    let labels = args.values("label");
    let mut merge_options = MergeOptions::default();
    for (slot, value) in labels.iter().take(3).enumerate() {
        merge_options.labels[slot] = value.to_string_lossy().as_bytes().to_vec();
    }
    if args.is_set("ours") {
        merge_options.favor = Favor::Ours;
    } else if args.is_set("theirs") {
        merge_options.favor = Favor::Theirs;
    } else if args.is_set("union") {
        merge_options.favor = Favor::Union;
    }
    if args.is_set("diff3") {
        merge_options.style = ConflictStyle::Diff3;
    } else if args.is_set("zdiff3") {
        merge_options.style = ConflictStyle::ZDiff3;
    }
    if let Some(value) = args.integer("marker-size") {
        merge_options.marker_size =
            usize::try_from(value).map_err(|_| Error::fatal("invalid marker size"))?;
    }
    let result =
        merge_file(&ours, &base, &theirs, &merge_options).map_err(|error| match error {
            Error::Exit(_, message) => Error::Exit(1, message),
            other => other,
        })?;
    if args.is_set("stdout") {
        io::stdout().lock().write_all(&result.content)?;
    } else {
        fs::write(&paths[0], &result.content)?;
    }
    if result.conflicts == 0 {
        Ok(())
    } else {
        Err(Error::Exit(result.exit_code(), String::new()))
    }
}
