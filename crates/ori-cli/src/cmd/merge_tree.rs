use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use ori_core::config::Config;
use ori_core::merge::{MergeOptions, merge_commits};
use ori_core::repo::Repository;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git merge-tree [--write-tree] [<options>] <branch1> <branch2>\n   or: git merge-tree [--trivial-merge] <base-tree> <branch1> <branch2>";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(
        None,
        "write-tree",
        false,
        "do a real merge instead of a trivial merge",
    ),
    Opt::boolean(None, "trivial-merge", false, "do a trivial merge only"),
    Opt::boolean(
        None,
        "messages",
        true,
        "also show informational/conflict messages",
    ),
    Opt::boolean(
        None,
        "quiet",
        false,
        "suppress all output; only exit status wanted",
    ),
    Opt::new(
        Some('z'),
        None,
        super::options::OptionKind::Boolean,
        false,
        None,
        "separate paths with the NUL character",
    ),
    Opt::boolean(
        None,
        "name-only",
        false,
        "list filenames without modes/oids/stages",
    ),
    Opt::boolean(
        None,
        "allow-unrelated-histories",
        false,
        "allow merging unrelated histories",
    ),
    Opt::boolean(
        None,
        "stdin",
        false,
        "perform multiple merges, one per line of input",
    ),
    Opt::string(
        None,
        "merge-base",
        "tree-ish",
        true,
        "specify a merge-base for the merge",
    ),
    Opt::string_list(
        Some('X'),
        "strategy-option",
        "option=value",
        true,
        "option for selected merge strategy",
    ),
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
    let config = Config::read_all(Some(&repo))?;
    let mut options = MergeOptions {
        rename_limit: config
            .value("merge.renamelimit")
            .or_else(|| config.value("diff.renamelimit"))
            .and_then(|value| value.parse().ok())
            .unwrap_or(0),
        ..MergeOptions::default()
    };
    if config.value("diff.renames").is_some_and(|value| {
        matches!(
            value.to_ascii_lowercase().as_str(),
            "false" | "no" | "off" | "0"
        )
    }) {
        options.find_renames = false;
    }
    for value in args.values("strategy-option") {
        let option = value.to_string_lossy();
        options.apply_strategy_option(&option)?;
    }
    let quiet = args.is_set("quiet");
    let result = if quiet {
        let existing_objects = loose_object_paths(&repo.objects_dir(), repo.hash.size())?;
        let result = merge_commits(&repo, left, right, &options);
        remove_new_loose_objects(&repo.objects_dir(), repo.hash.size(), &existing_objects)?;
        result?
    } else {
        merge_commits(&repo, left, right, &options)?
    };
    if !quiet {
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
    }
    if result.is_clean() {
        Ok(())
    } else {
        Err(Error::Exit(1, String::new()))
    }
}

fn loose_object_paths(objects_dir: &Path, hash_size: usize) -> Result<BTreeSet<PathBuf>> {
    let mut paths = BTreeSet::new();
    for entry in fs::read_dir(objects_dir)? {
        let entry = entry?;
        let prefix = entry.file_name();
        let Some(prefix) = prefix.to_str() else {
            continue;
        };
        if prefix.len() != 2 || !prefix.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            continue;
        }
        if !entry.file_type()?.is_dir() {
            continue;
        }
        for object in fs::read_dir(entry.path())? {
            let object = object?;
            let suffix = object.file_name();
            let Some(suffix) = suffix.to_str() else {
                continue;
            };
            if suffix.len() == hash_size * 2 - 2
                && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
                && object.file_type()?.is_file()
            {
                paths.insert(object.path());
            }
        }
    }
    Ok(paths)
}

fn remove_new_loose_objects(
    objects_dir: &Path,
    hash_size: usize,
    existing: &BTreeSet<PathBuf>,
) -> Result<()> {
    for object in loose_object_paths(objects_dir, hash_size)?.difference(existing) {
        match fs::remove_file(object) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if let Some(fanout) = object.parent() {
            match fs::remove_dir(fanout) {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                    ) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(())
}

fn commit_arg(repo: &Repository, arg: &std::ffi::OsStr) -> Result<ori_core::ObjectId> {
    let name = arg
        .to_str()
        .ok_or_else(|| Error::fatal("invalid object name"))?;
    ori_core::revision::resolve(repo, &format!("{name}^{{commit}}"))
}
