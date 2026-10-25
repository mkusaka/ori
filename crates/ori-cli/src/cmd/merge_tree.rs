use std::io::{self, Write};

use ori_core::merge::{MergeOptions, merge_commits};
use ori_core::repo::Repository;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str =
    "usage: git merge-tree [--write-tree] [<options>] <branch1> <branch2>";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(
        None,
        "write-tree",
        false,
        "do a real merge instead of a trivial merge",
    ),
    Opt::boolean(
        None,
        "messages",
        false,
        "show informational messages and conflicts",
    ),
    Opt::boolean(
        None,
        "name-only",
        false,
        "show only names of conflicted files",
    ),
    Opt::boolean(Some('z'), "z", false, "use NUL terminated output format"),
    Opt::string_list(
        Some('X'),
        "strategy-option",
        "option",
        false,
        "option for the merge strategy",
    ),
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
];

pub fn run(args: ParsedArgs) -> Result<()> {
    if args.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    if !args.is_set("write-tree") {
        return Err(Error::fatal("only --write-tree is supported"));
    }
    if args.arguments.len() != 2 {
        return Err(Error::Usage(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    let left = commit_arg(&repo, &args.arguments[0])?;
    let right = commit_arg(&repo, &args.arguments[1])?;
    let mut options = MergeOptions::default();
    for value in args.values("strategy-option") {
        let option = value.to_string_lossy();
        options.apply_strategy_option(&option)?;
    }
    let result = merge_commits(&repo, left, right, &options)?;
    let nul = args.is_set("z");
    let mut output = io::stdout().lock();
    output.write_all(result.tree.to_hex().as_bytes())?;
    output.write_all(if nul { b"\0" } else { b"\n" })?;
    if args.is_set("messages") || args.is_set("name-only") {
        if args.is_set("name-only") {
            for conflict in &result.conflicts {
                for path in &conflict.paths {
                    output.write_all(path)?;
                    output.write_all(if nul { b"\0" } else { b"\n" })?;
                }
            }
        } else {
            for message in &result.messages {
                output.write_all(&message.message)?;
                output.write_all(if nul { b"\0" } else { b"\n" })?;
            }
        }
        if !nul && (!args.is_set("name-only") || !result.conflicts.is_empty()) {
            output.write_all(b"\n")?;
        }
    }
    output.flush()?;
    if result.is_clean() {
        Ok(())
    } else {
        Err(Error::Exit(1, String::new()))
    }
}

fn commit_arg(repo: &Repository, arg: &std::ffi::OsStr) -> Result<ori_core::ObjectId> {
    let name = arg
        .to_str()
        .ok_or_else(|| Error::fatal("invalid object name"))?;
    ori_core::revision::resolve(repo, &format!("{name}^{{commit}}"))
}
