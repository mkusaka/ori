use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

use ori_core::merge_file::{ConflictStyle, Favor, MergeOptions, merge_file};
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs};

pub(super) const USAGE: &str = "usage: git merge-file [<options>] [-L <name1> [-L <orig> [-L <name2>]]] <file1> <orig-file> <file2>";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(Some('p'), "stdout", true, "send results to standard output"),
    Opt::boolean(
        None,
        "object-id",
        true,
        "use object IDs instead of filenames",
    ),
    Opt::boolean(None, "diff3", true, "use a diff3 based merge"),
    Opt::boolean(None, "zdiff3", true, "use a zealous diff3 based merge"),
    Opt::boolean(None, "ours", true, "for conflicts, use our version"),
    Opt::boolean(None, "theirs", true, "for conflicts, use their version"),
    Opt::boolean(None, "union", true, "for conflicts, use a union version"),
    Opt::string(
        None,
        "diff-algorithm",
        "algorithm",
        false,
        "choose a diff algorithm",
    ),
    Opt::new(
        Some('L'),
        None,
        OptionKind::StringList,
        false,
        Some("name"),
        "set labels for file1/orig-file/file2",
    ),
    Opt::new(
        None,
        Some("marker-size"),
        OptionKind::Integer {
            unit_suffixes: false,
        },
        true,
        Some("n"),
        "for conflicts, use this marker size",
    ),
    Opt::boolean(Some('q'), "quiet", true, "do not warn about conflicts"),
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
    let labels = args.values("L");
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
