use ori_core::commit::head_branch;
use ori_core::config::{Config, write_lockfile};
use ori_core::ident::{IdentityRole, build_identity};
use ori_core::merge::{self, MergeOptions, MergeResult};
use ori_core::repo::Repository;
use ori_core::worktree::WorktreeConversion;
use ori_core::{Error, ObjectId, Result};
use std::fs;

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git merge [<options>] [<commit>...]\n   or: git merge --abort\n   or: git merge --continue";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(
        Some('n'),
        "no-stat",
        false,
        "do not show a diffstat at the end of the merge",
    ),
    Opt::boolean(
        None,
        "stat",
        true,
        "show a diffstat at the end of the merge",
    ),
    Opt::boolean(None, "summary", true, "synonym to --stat"),
    Opt::boolean(
        None,
        "compact-summary",
        true,
        "show a compact-summary at the end of the merge",
    ),
    Opt::optional(
        None,
        "log",
        "n",
        true,
        "add (at most <n>) entries from shortlog to merge commit message",
    ),
    Opt::boolean(
        None,
        "squash",
        true,
        "create a single commit instead of doing a merge",
    ),
    Opt::boolean(
        None,
        "commit",
        true,
        "perform a commit if the merge succeeds (default)",
    ),
    Opt::boolean(Some('e'), "edit", true, "edit message before committing"),
    Opt::string(
        None,
        "cleanup",
        "mode",
        true,
        "how to strip spaces and #comments from message",
    ),
    Opt::boolean(None, "ff", true, "allow fast-forward (default)"),
    Opt::boolean(
        None,
        "ff-only",
        false,
        "abort if fast-forward is not possible",
    ),
    Opt::boolean(
        None,
        "rerere-autoupdate",
        true,
        "update the index with reused conflict resolution if possible",
    ),
    Opt::boolean(
        None,
        "verify-signatures",
        true,
        "verify that the named commit has a valid GPG signature",
    ),
    Opt::string(
        Some('s'),
        "strategy",
        "strategy",
        true,
        "merge strategy to use",
    ),
    Opt::string_list(
        Some('X'),
        "strategy-option",
        "option=value",
        true,
        "option for selected merge strategy",
    ),
    Opt::string_list(
        Some('m'),
        "message",
        "message",
        true,
        "merge commit message (for a non-fast-forward merge)",
    ),
    Opt::string(Some('F'), "file", "path", true, "read message from file"),
    Opt::string(
        None,
        "into-name",
        "name",
        true,
        "use <name> instead of the real target",
    ),
    Opt::boolean(Some('v'), "verbose", true, "be more verbose"),
    Opt::boolean(Some('q'), "quiet", true, "be more quiet"),
    Opt::boolean(None, "abort", true, "abort the current in-progress merge"),
    Opt::boolean(
        None,
        "quit",
        true,
        "--abort but leave index and working tree alone",
    ),
    Opt::boolean(
        None,
        "continue",
        true,
        "continue the current in-progress merge",
    ),
    Opt::boolean(
        None,
        "allow-unrelated-histories",
        true,
        "allow merging unrelated histories",
    ),
    Opt::boolean(None, "progress", true, "force progress reporting"),
    Opt::optional(Some('S'), "gpg-sign", "key-id", true, "GPG sign commit"),
    Opt::boolean(
        None,
        "autostash",
        true,
        "automatically stash/stash pop before and after",
    ),
    Opt::boolean(
        None,
        "overwrite-ignore",
        true,
        "update ignored files (default)",
    ),
    Opt::boolean(None, "signoff", true, "add a Signed-off-by trailer"),
    Opt::boolean(
        None,
        "no-verify",
        false,
        "bypass pre-merge-commit and commit-msg hooks",
    ),
    Opt::boolean(None, "verify", false, "opposite of --no-verify"),
];

pub fn run(args: ParsedArgs) -> Result<()> {
    if args.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let mode_count = ["abort", "continue", "quit"]
        .iter()
        .filter(|name| args.is_set(name))
        .count();
    if mode_count > 1 || (mode_count == 1 && !args.arguments.is_empty()) {
        return Err(Error::Usage(format!("{USAGE}\n")));
    }
    if args.is_set("squash") && args.boolean("ff") == Some(false) {
        return Err(Error::fatal(
            "options '--squash' and '--no-ff.' cannot be used together",
        ));
    }
    if args.is_set("squash") && args.boolean("commit") == Some(true) {
        return Err(Error::fatal(
            "options '--squash' and '--commit.' cannot be used together",
        ));
    }
    let repo = Repository::discover()?;
    if args.is_set("abort") {
        return abort(&repo);
    }
    if args.is_set("quit") {
        remove_merge_state(&repo)?;
        return Ok(());
    }
    if args.is_set("continue") {
        return continue_merge(&repo, &args);
    }
    if args.arguments.is_empty() {
        return Err(Error::Usage(format!("{USAGE}\n")));
    }
    if repo.git_dir.join("MERGE_HEAD").exists() {
        return Err(Error::fatal(
            "You have not concluded your merge (MERGE_HEAD exists).",
        ));
    }
    let ours = repo.resolve_ref("HEAD")?;
    let pre_merge_status = repo.status_snapshot("no", false)?;
    let staged_changes = pre_merge_status
        .items
        .iter()
        .filter(|item| item.index_status != ' ')
        .collect::<Vec<_>>();
    if !staged_changes.is_empty() {
        let mut message = String::from(
            "error: Your local changes to the following files would be overwritten by merge:\n",
        );
        for item in staged_changes {
            message.push_str(&format!("\t{}\n", String::from_utf8_lossy(&item.path)));
        }
        message.push_str("Please commit or stash them before you merge.\nAborting\n");
        return Err(Error::Exit(1, message));
    }
    let mut targets = args
        .arguments
        .iter()
        .map(|arg| {
            let name = arg
                .to_str()
                .ok_or_else(|| Error::fatal("invalid object name"))?;
            ori_core::revision::resolve(&repo, &format!("{name}^{{commit}}"))
        })
        .collect::<Result<Vec<_>>>()?;
    let config = Config::read_all(Some(&repo))?;
    if let Some(branch) = head_branch(&repo)
        && let Some(value) = config.value(&format!("branch.{branch}.mergeoptions"))
    {
        ori_core::config::split_cmdline(value).map_err(|_| {
            Error::fatal(format!(
                "Bad branch.{branch}.mergeoptions string: unclosed quote"
            ))
        })?;
    }
    let configured_key = if targets.len() > 1 {
        "pull.octopus"
    } else {
        "pull.twohead"
    };
    let mut strategy_names = args
        .values("strategy")
        .into_iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    if strategy_names.is_empty() {
        strategy_names = config
            .value(configured_key)
            .unwrap_or(if targets.len() > 1 { "octopus" } else { "ort" })
            .split_whitespace()
            .map(str::to_owned)
            .collect();
    } else {
        strategy_names = strategy_names
            .into_iter()
            .flat_map(|value| {
                value
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect();
    }
    let strategy = if targets.len() > 1 {
        strategy_names
            .iter()
            .find(|name| name.as_str() == "octopus")
            .cloned()
            .or_else(|| strategy_names.first().cloned())
    } else {
        strategy_names
            .iter()
            .find(|name| matches!(name.as_str(), "ort" | "recursive" | "ours"))
            .cloned()
            .or_else(|| strategy_names.first().cloned())
    };
    if strategy
        .as_deref()
        .is_some_and(|name| !matches!(name, "ort" | "recursive" | "resolve" | "ours" | "octopus"))
    {
        return Err(Error::fatal("merge strategy not supported by this build"));
    }
    if targets.len() > 1 && strategy.as_deref() != Some("octopus") {
        write_state(&repo, "ORIG_HEAD", format!("{ours}\n").as_bytes())?;
        if matches!(strategy.as_deref(), Some("ort" | "recursive" | "resolve")) {
            let name = strategy.as_deref().unwrap_or("recursive");
            return Err(Error::Exit(
                2,
                format!(
                    "error: Not handling anything other than two heads merge.\nMerge with strategy {name} failed."
                ),
            ));
        }
        return Err(Error::fatal(
            "Octopus cannot be used with strategies other than octopus.",
        ));
    }
    targets = reduce_merge_heads(&repo, ours, &targets)?;
    if strategy.as_deref() == Some("resolve")
        && targets.len() == 1
        && ori_core::revision::merge_bases(&repo, &[ours, targets[0]])?.len() > 1
    {
        return Err(Error::fatal(
            "the resolve strategy does not support criss-cross merges",
        ));
    }
    if targets.is_empty() {
        if !args.is_set("quiet") {
            println!("Already up to date.");
        }
        return Ok(());
    }
    let target = targets[0];
    let mut options = MergeOptions {
        allow_unrelated_histories: args.is_set("allow-unrelated-histories"),
        rename_limit: config
            .value("merge.renamelimit")
            .or_else(|| config.value("diff.renamelimit"))
            .and_then(|value| value.parse().ok())
            .unwrap_or(0),
        ..MergeOptions::default()
    };
    if let Some(label) = args.arguments.first().and_then(|arg| arg.to_str()) {
        options.labels[2] = label.as_bytes().to_vec();
    }
    for value in args.values("strategy-option") {
        options.apply_strategy_option(&value.to_string_lossy())?;
    }
    let mut result = if strategy.as_deref() == Some("ours") {
        let tree = ori_core::revision::read_commit(&repo, ours)?.tree;
        merge::merge_tree_ids(&repo, tree, tree, tree, &options)?
    } else {
        let mut result = merge::merge_commits(&repo, ours, target, &options)?;
        for incoming in targets.iter().skip(1) {
            let bases = ori_core::revision::merge_bases(&repo, &[ours, *incoming])?;
            let base_tree = match bases.as_slice() {
                [] if options.allow_unrelated_histories => ori_core::merge::empty_tree(&repo)?,
                [] => return Err(Error::fatal("refusing to merge unrelated histories")),
                [base] => ori_core::revision::read_commit(&repo, *base)?.tree,
                many => merge::virtual_merge_base(&repo, many, &options, 0)?,
            };
            result = merge::merge_tree_ids(
                &repo,
                base_tree,
                result.tree,
                ori_core::revision::read_commit(&repo, *incoming)?.tree,
                &options,
            )?;
            if !result.is_clean() {
                break;
            }
        }
        result
    };
    merge::reset_worktree_update_base(
        &repo,
        &mut result,
        ori_core::revision::read_commit(&repo, ours)?.tree,
    )?;
    if !args.is_set("quiet")
        && let Some(limit) = result.rename_limit_exceeded
    {
        eprintln!("warning: exhaustive rename detection was skipped due to too many files.");
        eprintln!(
            "warning: you may want to set your merge.renamelimit variable to at least {limit} and retry the command."
        );
    }
    let squash = args.is_set("squash");
    let no_ff = args.boolean("ff") == Some(false);
    let is_ff = targets.len() == 1
        && strategy.as_deref() != Some("ours")
        && ori_core::revision::reachable_commits(&repo, &[target], false)?.contains_key(&ours);
    if args.is_set("ff-only") && !is_ff {
        return Err(Error::fatal("Not possible to fast-forward, aborting."));
    }
    let fast_forward = is_ff && !no_ff && !squash;
    if fast_forward {
        write_state(&repo, "ORIG_HEAD", format!("{ours}\n").as_bytes())?;
        merge::apply_worktree_updates(&repo, &result)?;
        let config = Config::read_all(Some(&repo))?;
        let committer = identity(&config, IdentityRole::Committer)?;
        repo.update_head(
            target,
            &committer,
            &format!("merge {}: Fast-forward", target),
        )?;
        if !args.is_set("quiet") {
            report_fast_forward(&repo, ours, target, &result)?;
        }
        return Ok(());
    }
    if args.is_set("ff-only") {
        return Err(Error::fatal("Not possible to fast-forward, aborting."));
    }
    write_state(&repo, "ORIG_HEAD", format!("{ours}\n").as_bytes())?;
    merge::apply_worktree_updates(&repo, &result)?;
    if !result.is_clean() {
        let autoupdate = args.boolean("rerere-autoupdate").unwrap_or_else(|| {
            config
                .value("rerere.autoupdate")
                .is_some_and(ori_core::config::is_true)
        });
        for path in ori_core::rerere::handle_conflicts(&repo, autoupdate)? {
            eprintln!("Recorded preimage for '{}'", String::from_utf8_lossy(&path));
        }
    }
    let mut message = args
        .values("message")
        .iter()
        .map(|v| v.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\n\n");
    if message.is_empty() {
        let names = targets
            .iter()
            .map(|target| {
                args.arguments
                    .iter()
                    .find(|arg| {
                        arg.to_str().is_some_and(|name| {
                            ori_core::revision::resolve(&repo, &format!("{name}^{{commit}}")).ok()
                                == Some(*target)
                        })
                    })
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .unwrap_or_else(|| short(*target))
            })
            .collect::<Vec<_>>();
        message = if names.len() == 1 {
            format!("Merge branch '{}'", names[0])
        } else {
            let last = names.last().expect("non-empty merge target list");
            let prefix = names[..names.len() - 1]
                .iter()
                .map(|name| format!("'{name}'"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("Merge branches {prefix} and '{last}'")
        };
    }
    if !message.ends_with('\n') {
        message.push('\n');
    }
    if squash {
        write_state(&repo, "SQUASH_MSG", message.as_bytes())?;
        if !args.is_set("quiet") {
            println!("Squash commit -- not updating HEAD");
        }
        return Ok(());
    }
    if !result.is_clean() {
        let merge_heads = targets
            .iter()
            .map(|oid| format!("{oid}\n"))
            .collect::<String>();
        write_state(&repo, "MERGE_HEAD", merge_heads.as_bytes())?;
        write_state(&repo, "ORIG_HEAD", format!("{ours}\n").as_bytes())?;
        write_state(&repo, "MERGE_MSG", message.as_bytes())?;
        write_state(&repo, "MERGE_MODE", b"")?;
        write_state(&repo, "AUTO_MERGE", format!("{}\n", result.tree).as_bytes())?;
        for item in &result.messages {
            println!("{}", String::from_utf8_lossy(&item.message));
        }
        println!("Automatic merge failed; fix conflicts and then commit the result.");
        return Err(Error::Exit(1, String::new()));
    }
    if args.boolean("commit") == Some(false) {
        write_state(
            &repo,
            "MERGE_HEAD",
            &targets
                .iter()
                .map(|oid| format!("{oid}\n"))
                .collect::<String>()
                .into_bytes(),
        )?;
        write_state(&repo, "ORIG_HEAD", format!("{ours}\n").as_bytes())?;
        write_state(&repo, "MERGE_MSG", message.as_bytes())?;
        write_state(&repo, "MERGE_MODE", b"")?;
        write_state(&repo, "AUTO_MERGE", format!("{}\n", result.tree).as_bytes())?;
        if !args.is_set("quiet") {
            eprintln!("Automatic merge went well; stopped before committing as requested");
        }
        return Ok(());
    }
    let config = Config::read_all(Some(&repo))?;
    let author = identity(&config, IdentityRole::Author)?;
    let committer = identity(&config, IdentityRole::Committer)?;
    let index = repo.read_index()?;
    let parents = std::iter::once(ours)
        .chain(targets.iter().copied())
        .collect();
    repo.commit_index(
        &index,
        parents,
        author,
        committer,
        Vec::new(),
        message.into_bytes(),
        "merge",
    )?;
    remove_merge_state(&repo)?;
    if !args.is_set("quiet") {
        println!(
            "Merge made by the '{}' strategy.",
            strategy.as_deref().unwrap_or("ort")
        );
    }
    Ok(())
}

fn reduce_merge_heads(
    repo: &Repository,
    ours: ObjectId,
    targets: &[ObjectId],
) -> Result<Vec<ObjectId>> {
    let ancestors_of_ours = ori_core::revision::reachable_commits(repo, &[ours], false)?;
    let mut retained = Vec::new();
    for (index, target) in targets.iter().enumerate() {
        if ancestors_of_ours.contains_key(target) || retained.contains(target) {
            continue;
        }
        let mut redundant = false;
        for (other_index, other) in targets.iter().enumerate() {
            if index != other_index
                && ori_core::revision::reachable_commits(repo, &[*other], false)?
                    .contains_key(target)
            {
                redundant = true;
                break;
            }
        }
        if !redundant {
            retained.push(*target);
        }
    }
    Ok(retained)
}

fn continue_merge(repo: &Repository, args: &ParsedArgs) -> Result<()> {
    let heads = fs::read_to_string(repo.git_dir.join("MERGE_HEAD"))
        .map_err(|_| Error::fatal("There is no merge in progress (MERGE_HEAD missing)."))?;
    let parents = heads
        .lines()
        .map(|line| ObjectId::from_hex(repo.hash, line))
        .collect::<Result<Vec<_>>>()?;
    let head = repo.resolve_ref("HEAD")?;
    let index = repo.read_index()?;
    if index.entries.iter().any(|entry| entry.stage() != 0) {
        return Err(Error::fatal(
            "Committing is not possible because you have unmerged files.",
        ));
    }
    let config = Config::read_all(Some(repo))?;
    let author = identity(&config, IdentityRole::Author)?;
    let committer = identity(&config, IdentityRole::Committer)?;
    let mut message = fs::read(repo.git_dir.join("MERGE_MSG")).unwrap_or_default();
    if message.is_empty() {
        message = b"Merge\n".to_vec();
    }
    repo.commit_index(
        &index,
        std::iter::once(head).chain(parents).collect(),
        author,
        committer,
        Vec::new(),
        message,
        "merge",
    )?;
    remove_merge_state(repo)?;
    if !args.is_set("quiet") {
        println!("[{}] Merge", head_branch(repo).as_deref().unwrap_or("HEAD"));
    }
    Ok(())
}

fn abort(repo: &Repository) -> Result<()> {
    let original = fs::read_to_string(repo.git_dir.join("ORIG_HEAD"))
        .map_err(|_| Error::fatal("There is no merge to abort (MERGE_HEAD missing)."))?;
    let original = ObjectId::from_hex(repo.hash, original.trim())?;
    let auto_merge = fs::read_to_string(repo.git_dir.join("AUTO_MERGE"))
        .map_err(|_| Error::fatal("There is no merge to abort (MERGE_HEAD missing)."))?;
    let merged_tree = ObjectId::from_hex(repo.hash, auto_merge.trim())?;
    let original_tree = ori_core::revision::read_commit(repo, original)?.tree;
    let result = merge::merge_tree_ids(
        repo,
        merged_tree,
        merged_tree,
        original_tree,
        &MergeOptions::default(),
    )?;
    let root = ori_core::worktree::require_worktree(repo)?;
    let config = Config::read_all(Some(repo))?;
    let symlinks = config
        .value("core.symlinks")
        .is_none_or(ori_core::config::is_true);
    for update in &result.worktree_updates {
        let path = ori_core::worktree::worktree_path(root, &update.path);
        match (&update.entry, &update.data) {
            (Some(entry), Some(data)) => {
                let content =
                    repo.convert_worktree_content(&update.path, data, WorktreeConversion::Smudge)?;
                ori_core::worktree::checkout_blob(&path, entry, &content, symlinks, true)?
            }
            _ => match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path)?,
                Ok(_) => fs::remove_file(path)?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            },
        }
    }
    let mut index = repo.read_index()?;
    index.entries = repo.read_tree_entries(&original.to_hex())?;
    repo.write_index(&index)?;
    if repo.resolve_ref("HEAD").ok() != Some(original) {
        repo.update_head(
            original,
            &identity(&config, IdentityRole::Committer)?,
            "merge --abort",
        )?;
    }
    remove_merge_state(repo)
}

fn remove_merge_state(repo: &Repository) -> Result<()> {
    for name in [
        "MERGE_HEAD",
        "MERGE_MSG",
        "MERGE_MODE",
        "AUTO_MERGE",
        "SQUASH_MSG",
    ] {
        clear_state_file(repo, name)?;
    }
    Ok(())
}

fn clear_state_file(repo: &Repository, name: &str) -> Result<()> {
    match fs::remove_file(repo.git_dir.join(name)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn write_state(repo: &Repository, name: &str, bytes: &[u8]) -> Result<()> {
    write_lockfile(&repo.git_dir.join(name), bytes)
}

fn identity(config: &Config, role: IdentityRole) -> Result<ori_core::ident::Identity> {
    build_identity(
        role,
        |key| std::env::var(key).ok(),
        |key| config.value(key).map(str::to_owned),
        || std::env::var("HOSTNAME").ok(),
    )
}

fn report_fast_forward(
    repo: &Repository,
    from: ObjectId,
    to: ObjectId,
    result: &MergeResult,
) -> Result<()> {
    println!("Updating {}..{}", short(from), short(to));
    println!("Fast-forward");
    let changes = ori_core::tree_diff::compare(
        &ori_core::tree_diff::tree_snapshot(repo, &from.to_hex())?,
        &ori_core::tree_diff::tree_snapshot(repo, &to.to_hex())?,
    );
    for change in &changes {
        if let Some(entry) = change.new.as_ref().or(change.old.as_ref()) {
            println!(
                " {} | {} {}",
                String::from_utf8_lossy(&entry.path),
                if change.new.is_some() { 1 } else { 0 },
                if change.new.is_some() { "+" } else { "-" }
            );
        }
    }
    if !changes.is_empty() {
        println!(
            " {} file{} changed, {} insertion(+)",
            changes.len(),
            if changes.len() == 1 { "" } else { "s" },
            changes.len()
        );
        for change in &changes {
            if let Some(entry) = change.new.as_ref().or(change.old.as_ref()) {
                if change.old.is_none() {
                    println!(
                        " create mode {:o} {}",
                        entry.mode,
                        String::from_utf8_lossy(&entry.path)
                    );
                } else if change.new.is_none() {
                    println!(
                        " delete mode {:o} {}",
                        entry.mode,
                        String::from_utf8_lossy(&entry.path)
                    );
                }
            }
        }
    }
    let _ = result;
    Ok(())
}

fn short(oid: ObjectId) -> String {
    oid.to_hex()[..7].to_owned()
}
