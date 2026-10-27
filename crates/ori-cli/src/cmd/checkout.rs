use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Read;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
use std::path::Path;

use ori_core::config::{Config, write_lockfile};
use ori_core::ident::{IdentityRole, build_reflog_identity};
use ori_core::index::{Index, IndexEntry};
use ori_core::repo::Repository;
use ori_core::worktree::{
    WorktreeConversion, apply_stat, checkout_blob, entry_matches_worktree_with_conversion,
    os_bytes, prepare_worktree_path, remove_worktree_file, require_worktree, worktree_path,
};
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs, ParsedToken};

pub(super) const CHECKOUT_USAGE: &str = "usage: git checkout [<options>] <branch>\n   or: git checkout [<options>] [<branch>] -- <file>...";
pub(super) const SWITCH_USAGE: &str = "usage: git switch [<options>] [<branch>]";
pub(super) const RESTORE_USAGE: &str =
    "usage: git restore [<options>] [--source=<tree-ish>] [--] <pathspec>...";
pub(super) const RESET_USAGE: &str = "usage: git reset [<mode>] [<commit>]";

pub(super) const CHECKOUT_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::string(
        Some('b'),
        "branch",
        "branch",
        false,
        "create and switch to a branch",
    ),
    Opt::string(
        Some('B'),
        "force-branch",
        "branch",
        false,
        "create or reset and switch to a branch",
    ),
    Opt::string(
        Some('c'),
        "create",
        "branch",
        false,
        "create and switch to a branch",
    ),
    Opt::string(
        Some('C'),
        "force-create",
        "branch",
        false,
        "create or reset and switch to a branch",
    ),
    Opt::string(None, "orphan", "new-branch", false, "new unparented branch"),
    Opt::boolean(Some('d'), "detach", false, "detach HEAD at named commit"),
    Opt::boolean(Some('f'), "force", false, "force checkout"),
    Opt::boolean(None, "discard-changes", false, "force checkout"),
    Opt::boolean(None, "overlay", true, "use overlay mode"),
    Opt::boolean(Some('q'), "quiet", false, "suppress progress reporting"),
    Opt::boolean(
        None,
        "guess",
        true,
        "second guess 'git checkout <no-such-branch>'",
    ),
    Opt::boolean(None, "progress", true, "force progress reporting"),
    Opt::boolean(
        None,
        "ignore-other-worktrees",
        false,
        "do not check if another worktree owns the ref",
    ),
    Opt::boolean(
        None,
        "recurse-submodules",
        false,
        "update submodules recursively",
    ),
    Opt::optional(Some('t'), "track", "mode", true, "set up tracking mode"),
    Opt::boolean(
        None,
        "no-track",
        false,
        "do not set up tracking configuration",
    ),
    Opt::boolean(
        None,
        "merge",
        false,
        "perform a 3-way merge with the new branch",
    ),
    Opt::boolean(None, "patch", false, "select hunks interactively"),
    Opt::boolean(None, "ours", false, "checkout stage #2"),
    Opt::boolean(None, "theirs", false, "checkout stage #3"),
    Opt::string(None, "conflict", "style", false, "conflict style"),
    Opt::boolean(
        None,
        "ignore-skip-worktree-bits",
        false,
        "do not limit pathspecs to sparse entries",
    ),
    Opt::string(
        None,
        "pathspec-from-file",
        "file",
        false,
        "read pathspec from file",
    ),
    Opt::boolean(
        None,
        "pathspec-file-nul",
        false,
        "with --pathspec-from-file, pathspec elements are NUL-separated",
    ),
];
pub(super) const SWITCH_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::string(
        Some('c'),
        "create",
        "branch",
        false,
        "create and switch to a branch",
    ),
    Opt::string(
        Some('C'),
        "force-create",
        "branch",
        false,
        "create or reset and switch to a branch",
    ),
    Opt::boolean(Some('d'), "detach", false, "detach HEAD at named commit"),
    Opt::boolean(Some('f'), "force", false, "force checkout"),
    Opt::boolean(None, "discard-changes", false, "discard local changes"),
    Opt::boolean(Some('q'), "quiet", false, "suppress progress reporting"),
    Opt::boolean(
        None,
        "guess",
        true,
        "second guess 'git switch <no-such-branch>'",
    ),
    Opt::boolean(None, "progress", true, "force progress reporting"),
    Opt::boolean(
        None,
        "ignore-other-worktrees",
        false,
        "do not check if another worktree owns the ref",
    ),
    Opt::boolean(
        None,
        "recurse-submodules",
        false,
        "update submodules recursively",
    ),
    Opt::optional(Some('t'), "track", "mode", true, "set up tracking mode"),
    Opt::boolean(
        None,
        "no-track",
        false,
        "do not set up tracking configuration",
    ),
    Opt::string(None, "orphan", "new-branch", false, "new unparented branch"),
];

pub(super) const RESTORE_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::string(None, "source", "tree-ish", false, "which tree-ish to use"),
    Opt::boolean(None, "staged", false, "restore the index"),
    Opt::boolean(None, "worktree", false, "restore the working tree"),
    Opt::boolean(None, "ours", false, "checkout stage #2"),
    Opt::boolean(None, "theirs", false, "checkout stage #3"),
    Opt::boolean(Some('q'), "quiet", false, "suppress progress reporting"),
    Opt::boolean(None, "progress", true, "force progress reporting"),
    Opt::boolean(None, "ignore-unmerged", false, "ignore unmerged entries"),
    Opt::boolean(
        None,
        "ignore-skip-worktree-bits",
        false,
        "do not limit pathspecs to sparse entries",
    ),
    Opt::string(
        None,
        "pathspec-from-file",
        "file",
        false,
        "read pathspec from file",
    ),
    Opt::boolean(
        None,
        "pathspec-file-nul",
        false,
        "with --pathspec-from-file, pathspec elements are NUL-separated",
    ),
];

pub(super) const RESET_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(None, "soft", false, "reset only HEAD"),
    Opt::boolean(None, "mixed", false, "reset HEAD and index"),
    Opt::boolean(None, "hard", false, "reset HEAD, index, and working tree"),
    Opt::boolean(None, "merge", false, "reset HEAD, index, and working tree"),
    Opt::boolean(None, "keep", false, "reset HEAD but keep local changes"),
    Opt::boolean(Some('q'), "quiet", false, "be quiet, only report errors"),
    Opt::boolean(
        Some('N'),
        "intent-to-add",
        false,
        "record only the fact that the path will be added later",
    ),
    Opt::boolean(None, "refresh", true, "refresh the index after reset"),
    Opt::boolean(
        None,
        "recurse-submodules",
        false,
        "update submodules recursively",
    ),
    Opt::string(
        None,
        "pathspec-from-file",
        "file",
        false,
        "read pathspec from file",
    ),
    Opt::boolean(
        None,
        "pathspec-file-nul",
        false,
        "with --pathspec-from-file, pathspec elements are NUL-separated",
    ),
];

fn take_positionals(parsed: &ParsedArgs) -> Vec<OsString> {
    let mut skipped_separator = false;
    parsed
        .arguments
        .iter()
        .filter_map(|arg| {
            if !skipped_separator && arg == "--" {
                skipped_separator = true;
                None
            } else {
                Some(arg.clone())
            }
        })
        .collect()
}

pub fn switch(parsed: ParsedArgs) -> Result<()> {
    switch_impl(parsed, false)
}
pub fn checkout(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{CHECKOUT_USAGE}\n")));
    }
    if parsed.is_set("patch") && parsed.boolean("overlay") == Some(true) {
        return Err(Error::fatal(
            "options '-p' and '--overlay' cannot be used together",
        ));
    }
    let separator = parsed
        .ordered
        .iter()
        .position(|token| token == &ParsedToken::Argument(OsString::from("--")));
    let positionals = take_positionals(&parsed);
    if separator.is_none()
        && positionals.as_slice() == [OsString::from("-")]
        && parsed.value("pathspec-from-file").is_none()
    {
        return switch_impl(parsed, true);
    }
    if parsed.value("pathspec-from-file").is_some() {
        if parsed.is_set("patch") {
            return Err(Error::fatal(
                "options '--pathspec-from-file' and '--patch' cannot be used together",
            ));
        }
        if parsed.is_set("detach") {
            return Err(Error::fatal(
                "options '--pathspec-from-file' and '--detach' cannot be used together",
            ));
        }
        if separator.is_some() {
            return Err(Error::fatal(
                "'--pathspec-from-file' and pathspec arguments cannot be used together",
            ));
        }
        if positionals.len() > 1 {
            return Err(Error::fatal(
                "'--pathspec-from-file' and pathspec arguments cannot be used together",
            ));
        }
        return restore_checkout_paths(&parsed, positionals.first(), &[]);
    }
    if parsed.is_set("pathspec-file-nul") {
        return Err(Error::fatal(
            "the option '--pathspec-file-nul' requires '--pathspec-from-file'",
        ));
    }
    if positionals.is_empty()
        && parsed.is_set("force")
        && parsed.value("branch").is_none()
        && parsed.value("force-branch").is_none()
        && parsed.value("create").is_none()
        && parsed.value("force-create").is_none()
        && parsed.value("orphan").is_none()
    {
        let repo = Repository::discover()?;
        let current = ori_core::commit::head_branch(&repo)
            .or_else(|| repo.resolve_ref("HEAD").ok().map(|oid| oid.to_hex()))
            .ok_or_else(|| Error::fatal("not currently on any branch"))?;
        let mut current_checkout = parsed.clone();
        current_checkout.arguments.push(OsString::from(current));
        return switch_impl(current_checkout, true);
    }
    if let Some(separator) = separator {
        let before = parsed.ordered[..separator]
            .iter()
            .filter_map(|token| match token {
                ParsedToken::Argument(arg) if arg != "--" => Some(arg.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        let after = parsed.ordered[separator + 1..]
            .iter()
            .filter_map(|token| match token {
                ParsedToken::Argument(arg) => Some(arg.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        return restore_checkout_paths(&parsed, before.first(), &after);
    }
    if positionals.len() >= 2 {
        return restore_checkout_paths(&parsed, positionals.first(), &positionals[1..]);
    }
    if positionals.len() == 1
        && parsed.value("branch").is_none()
        && parsed.value("force-branch").is_none()
        && parsed.value("create").is_none()
        && parsed.value("force-create").is_none()
        && parsed.value("orphan").is_none()
    {
        let repo = Repository::discover()?;
        let revision = format!("{}^{{commit}}", positionals[0].to_string_lossy());
        if ori_core::revision::resolve(&repo, &revision).is_err() {
            return restore_checkout_paths(&parsed, None, &positionals);
        }
    }
    switch_impl(parsed, true)
}
pub fn restore(parsed: ParsedArgs) -> Result<()> {
    restore_impl(parsed)
}
pub fn reset(parsed: ParsedArgs) -> Result<()> {
    reset_impl(parsed)
}

fn restore_checkout_paths(
    parsed: &ParsedArgs,
    source: Option<&OsString>,
    paths: &[OsString],
) -> Result<()> {
    let mut path_args = parsed.clone();
    path_args.options.retain(|option| {
        matches!(
            option.name.as_str(),
            "help"
                | "ours"
                | "theirs"
                | "ignore-skip-worktree-bits"
                | "ignore-unmerged"
                | "quiet"
                | "progress"
                | "overlay"
                | "pathspec-from-file"
                | "pathspec-file-nul"
        )
    });
    path_args.arguments = paths.to_vec();
    if let Some(source) = source {
        path_args.options.push(super::options::ParsedOption {
            name: "source".to_owned(),
            value: Some(source.clone()),
            negated: false,
        });
        // `checkout <tree-ish> -- <paths>` updates the index as well.
        path_args.options.push(super::options::ParsedOption {
            name: "staged".to_owned(),
            value: None,
            negated: false,
        });
    }
    path_args.options.push(super::options::ParsedOption {
        name: "worktree".to_owned(),
        value: None,
        negated: false,
    });
    restore_impl(path_args)
}

fn switch_impl(parsed: ParsedArgs, checkout: bool) -> Result<()> {
    let usage = if checkout {
        CHECKOUT_USAGE
    } else {
        SWITCH_USAGE
    };
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{usage}\n")));
    }
    let mut create = None::<(String, bool)>;
    for option in &parsed.options {
        let force_create = matches!(option.name.as_str(), "force-branch" | "force-create");
        if matches!(
            option.name.as_str(),
            "branch" | "force-branch" | "create" | "force-create"
        ) && let Some(value) = option.value.as_deref()
        {
            create = Some((value.to_string_lossy().into_owned(), force_create));
        }
    }
    let detach = parsed.is_set("detach");
    let orphan = parsed
        .value("orphan")
        .map(|value| value.to_string_lossy().into_owned());
    let force = parsed.is_set("force") || parsed.is_set("discard-changes");
    let quiet = parsed.is_set("quiet");
    let positionals = take_positionals(&parsed)
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let invalid_orphan_positionals = if checkout {
        positionals.len() > 1
    } else {
        !positionals.is_empty()
    };
    if orphan.is_some()
        && (create.is_some() || detach || parsed.is_set("track") || invalid_orphan_positionals)
    {
        return Err(usage_error(
            "--orphan cannot be combined with a start point or branch creation options",
            usage,
        ));
    }
    let repo = Repository::discover()?;
    let root = require_worktree(&repo)?.to_path_buf();
    let index = repo.read_index()?;
    let old_oid = repo.resolve_ref("HEAD").ok();
    let old_entries = repo.read_tree_entries("HEAD").unwrap_or_default();
    if let Some(name) = orphan {
        let config = Config::read_all(Some(&repo))?;
        if let Some(startpoint) = positionals.first() {
            let target = ori_core::revision::resolve(&repo, &format!("{startpoint}^{{commit}}"))?;
            checkout_orphan_start_point(&repo, &root, &old_entries, target, force)?;
        } else if !checkout {
            for entry in &old_entries {
                let path = worktree_path(&root, &entry.path);
                let clean = if let Some(staged) = index.find(&entry.path, 0) {
                    staged.oid == entry.oid
                        && staged.mode == entry.mode
                        && entry_matches_worktree_with_conversion(
                            &repo,
                            entry,
                            &path,
                            &entry.path,
                            true,
                            true,
                        )?
                } else {
                    false
                };
                if force || clean {
                    remove_worktree_file(&root, &path)?;
                }
            }
            let mut orphan_index = index;
            orphan_index.entries.clear();
            repo.write_index(&orphan_index)?;
        }
        let committer = build_reflog_identity(
            IdentityRole::Committer,
            |key| std::env::var(key).ok(),
            |key| config.value(key).map(str::to_owned),
            || {
                std::env::var("HOSTNAME")
                    .ok()
                    .or_else(|| Some("localhost".into()))
            },
        )?;
        let from = ori_core::commit::head_branch(&repo).or_else(|| old_oid.map(short_oid));
        repo.log_head_checkout(
            old_oid,
            ObjectId::null(repo.hash),
            &committer,
            from.as_deref().unwrap_or("HEAD"),
            &name,
        )?;
        repo.set_symbolic_head(&format!("refs/heads/{name}"))?;
        if !quiet {
            feedback(checkout, &format!("Switched to a new branch '{name}'"));
        }
        return Ok(());
    }
    if detach && create.is_none() && positionals.is_empty() {
        let target = old_oid.ok_or_else(|| Error::fatal("You are on a branch yet to be born"))?;
        repo.set_detached_head(target)?;
        if !quiet {
            feedback(
                checkout,
                &format!(
                    "HEAD is now at {} {}",
                    short_oid(target),
                    commit_title(&repo, target)
                ),
            );
        }
        return Ok(());
    }
    let target_name = if let Some((name, _)) = &create {
        name.clone()
    } else {
        positionals
            .first()
            .cloned()
            .ok_or_else(|| usage_error("a branch name is required", usage))?
    };
    let target_name = if target_name == "-" {
        ori_core::revision::previous_checkout(&repo, 1)?
    } else {
        target_name
    };
    let default_start = old_oid
        .map(|oid| oid.to_hex())
        .unwrap_or_else(|| "HEAD".to_owned());
    let branch_ref = if target_name.starts_with("refs/heads/") {
        target_name.clone()
    } else {
        format!("refs/heads/{target_name}")
    };
    let branch_target = repo.resolve_ref(&branch_ref).ok();
    if parsed.is_set("track") && create.is_none() && branch_target.is_some() {
        return Err(Error::fatal(format!(
            "'{}' is not a valid remote branch name",
            positionals
                .first()
                .map(String::as_str)
                .unwrap_or(&target_name)
        )));
    }
    if create.is_some() && positionals.is_empty() && old_oid.is_none() {
        repo.set_symbolic_head(&branch_ref)?;
        if !quiet {
            feedback(
                checkout,
                &format!("Switched to a new branch '{target_name}'"),
            );
        }
        return Ok(());
    }
    let target = if create.is_some() {
        let startpoint = positionals.first().unwrap_or(&default_start);
        ori_core::revision::resolve(&repo, &format!("{startpoint}^{{commit}}"))?
    } else if let Some(target) = branch_target {
        target
    } else {
        let target = ori_core::revision::resolve(&repo, &format!("{target_name}^{{commit}}"))?;
        if !checkout && !detach {
            return Err(expected_branch_error(&repo, &target_name)?);
        }
        target
    };
    let tracking = if let Some((name, _)) = &create {
        let tracking_start = positionals
            .first()
            .cloned()
            .or_else(|| {
                ori_core::commit::head_branch(&repo).map(|branch| format!("refs/heads/{branch}"))
            })
            .unwrap_or_else(|| default_start.clone());
        super::branch::branch_tracking_configuration(
            &repo,
            name,
            &tracking_start,
            parsed.is_set("track"),
            parsed.value("track").and_then(|value| value.to_str()),
            parsed.is_set("no-track"),
        )?
    } else {
        None
    };
    let target_entries = repo.read_tree_entries(&target.to_hex())?;
    let old_map = entry_map(&old_entries);
    let new_map = entry_map(&target_entries);
    let index_map = entry_map(&index.entries);
    if !force {
        for path in old_map
            .keys()
            .chain(new_map.keys())
            .collect::<BTreeSet<_>>()
        {
            let old = old_map.get(path);
            let new = new_map.get(path);
            if same_entry(old, new) {
                continue;
            }
            let idx = index_map.get(path);
            let local_staged = !same_entry(idx, old) && !same_entry(idx, new);
            let worktree_path = worktree_path(&root, path);
            let local_work = if let Some(entry) = idx {
                if entry.mode & 0o170000 == 0o160000 {
                    let submodule = Repository::open_worktree(&worktree_path).ok();
                    submodule.as_ref().is_some_and(|submodule| {
                        submodule
                            .resolve_ref("HEAD")
                            .is_ok_and(|head| head != entry.oid)
                            || submodule.status_snapshot("all", false).is_ok_and(|status| {
                                status.items.iter().any(|item| {
                                    item.untracked
                                        || item.index_status != ' '
                                        || item.worktree_status != ' '
                                })
                            })
                    })
                } else {
                    fs::symlink_metadata(&worktree_path).is_ok()
                        && !entry_matches_worktree_with_conversion(
                            &repo,
                            entry,
                            &worktree_path,
                            &entry.path,
                            true,
                            true,
                        )?
                }
            } else {
                false
            };
            if local_staged || local_work {
                return Err(Error::Exit(
                    1,
                    format!(
                        "error: Your local changes to the following files would be overwritten by checkout:\n\t{}\nPlease commit your changes or stash them before you switch branches.\nAborting\n",
                        String::from_utf8_lossy(path)
                    ),
                ));
            }
        }
        for (path, entry) in &new_map {
            let absolute = worktree_path(&root, path);
            let existing_submodule =
                entry.mode & 0o170000 == 0o160000 && Repository::open_worktree(&absolute).is_ok();
            if !old_map.contains_key(path)
                && !index_map.contains_key(path)
                && worktree_path_obstructed(&root, &absolute, &old_map, &index_map)
                && !existing_submodule
            {
                return Err(Error::Exit(
                    1,
                    format!(
                        "error: The following untracked working tree files would be overwritten by checkout:\n\t{}\nPlease move or remove them before you switch branches.\nAborting\n",
                        String::from_utf8_lossy(path)
                    ),
                ));
            }
        }
    }
    let mut changed = old_map
        .keys()
        .chain(new_map.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    changed.sort_by(|left, right| {
        is_gitattributes_path(right)
            .cmp(&is_gitattributes_path(left))
            .then_with(|| left.cmp(right))
    });
    for path in changed {
        if same_entry(old_map.get(path), new_map.get(path)) && !force {
            continue;
        }
        let absolute = worktree_path(&root, path);
        if let Some(entry) = new_map.get(path) {
            if entry.mode & 0o170000 == 0o160000 {
                if parsed.is_set("recurse-submodules") {
                    super::submodule::checkout_existing(&absolute, entry.oid, force)?;
                }
                continue;
            }
            prepare_worktree_path(&root, &absolute)?;
            let object = repo.read_object(&entry.oid)?;
            let content = repo.convert_worktree_content_with_index(
                &entry.path,
                &object.data,
                WorktreeConversion::Smudge,
                &target_entries,
            )?;
            checkout_blob(&absolute, entry, &content, true, true)?;
        } else if old_map
            .get(path)
            .is_some_and(|entry| entry.mode & 0o170000 == 0o160000)
            && absolute.is_dir()
            && fs::read_dir(&absolute).is_ok_and(|mut entries| entries.next().is_none())
        {
            fs::remove_dir(&absolute)?;
        } else {
            remove_worktree_file(&root, &absolute)?;
        }
    }
    let mut new_index = Index::new(index.version, repo.hash)?;
    new_index.entries = target_entries;
    for (path, entry) in &index_map {
        if !force
            && same_entry(old_map.get(path), new_map.get(path))
            && !same_entry(Some(entry), old_map.get(path))
        {
            new_index.remove(path, 0);
            new_index.insert(entry.clone())?;
        }
    }
    refresh_stats(&root, &mut new_index);
    repo.write_index(&new_index)?;
    if let Some((name, replace)) = &create {
        repo.create_branch_ref(name, target, *replace)?;
        if let Some((remote, merges, label)) = tracking {
            super::branch::write_branch_tracking(&repo, name, &remote, &merges)?;
            println!("branch '{name}' set up to track '{label}'.");
        }
    }
    let stay_on_current_head =
        checkout && !detach && create.is_none() && target_name == "HEAD" && old_oid == Some(target);
    let detach_target = detach || (create.is_none() && branch_target.is_none());
    let ambiguous_branch_tag = checkout
        && create.is_none()
        && branch_target.is_some()
        && !target_name.starts_with("refs/")
        && repo
            .resolve_ref(&format!("refs/tags/{target_name}"))
            .is_ok();
    if ambiguous_branch_tag {
        eprintln!("warning: refname '{target_name}' is ambiguous.");
    }
    if !stay_on_current_head {
        let config = Config::read_all(Some(&repo))?;
        let committer = build_reflog_identity(
            IdentityRole::Committer,
            |name| std::env::var(name).ok(),
            |key| config.value(key).map(str::to_owned),
            || {
                std::env::var("HOSTNAME")
                    .ok()
                    .or_else(|| Some("localhost".into()))
            },
        )?;
        let from = ori_core::commit::head_branch(&repo).or_else(|| old_oid.map(short_oid));
        repo.log_head_checkout(
            old_oid,
            target,
            &committer,
            from.as_deref().unwrap_or("HEAD"),
            &target_name,
        )?;
        if detach_target {
            repo.set_detached_head(target)?;
        } else if let Some((name, _)) = &create {
            repo.set_symbolic_head(&format!("refs/heads/{name}"))?;
        } else {
            repo.set_symbolic_head(&branch_ref)?;
        }
    }
    if force {
        clear_operation_state(&repo)?;
    }
    if parsed.is_set("recurse-submodules") {
        super::submodule::recurse_update(&repo, &root, true, quiet)?;
    }
    if !quiet && !stay_on_current_head {
        if detach_target {
            let text = commit_title(&repo, target);
            feedback(
                checkout,
                &format!("HEAD is now at {} {}", short_oid(target), text),
            );
        } else if create.is_some() {
            feedback(
                checkout,
                &format!("Switched to a new branch '{target_name}'"),
            );
        } else {
            feedback(checkout, &format!("Switched to branch '{target_name}'"));
        }
    }
    Ok(())
}

fn clear_operation_state(repo: &Repository) -> Result<()> {
    clear_reset_state(repo)?;
    remove_state_file(repo, "REBASE_HEAD")?;
    remove_state_dir(repo, "rebase-merge")?;
    remove_state_dir(repo, "rebase-apply")
}

fn clear_reset_state(repo: &Repository) -> Result<()> {
    for name in [
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "MERGE_HEAD",
        "MERGE_MSG",
        "MERGE_MODE",
        "AUTO_MERGE",
    ] {
        remove_state_file(repo, name)?;
    }
    remove_state_dir(repo, "sequencer")
}

fn remove_state_file(repo: &Repository, name: &str) -> Result<()> {
    match fs::remove_file(repo.git_dir.join(name)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn remove_state_dir(repo: &Repository, name: &str) -> Result<()> {
    match fs::remove_dir_all(repo.git_dir.join(name)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn expected_branch_error(repo: &Repository, name: &str) -> Result<Error> {
    let config = Config::read_all(Some(repo))?;
    let message = format!("a branch is expected, got commit '{name}'");
    if config
        .value("advice.suggestDetachingHead")
        .is_none_or(ori_core::config::is_true)
    {
        Ok(Error::Exit(
            128,
            format!(
                "fatal: {message}\nhint: If you want to detach HEAD at the commit, try again with the --detach option."
            ),
        ))
    } else {
        Ok(Error::fatal(message))
    }
}

fn restore_impl(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{RESTORE_USAGE}\n")));
    }
    let source = parsed
        .value("source")
        .map(|value| value.to_string_lossy().into_owned());
    let staged = parsed.is_set("staged");
    let mut worktree = parsed.is_set("worktree");
    let ours = parsed.is_set("ours");
    let theirs = parsed.is_set("theirs");
    let mut paths = take_positionals(&parsed);
    if let Some(file) = parsed.value("pathspec-from-file") {
        if !paths.is_empty() {
            return Err(Error::fatal(
                "'--pathspec-from-file' and pathspec arguments cannot be used together",
            ));
        }
        paths = read_pathspec_file(file, parsed.is_set("pathspec-file-nul"))?;
    } else if parsed.is_set("pathspec-file-nul") {
        return Err(Error::fatal(
            "the option '--pathspec-file-nul' requires '--pathspec-from-file'",
        ));
    }
    if paths.is_empty() {
        return Err(usage_error("pathspec required", RESTORE_USAGE));
    }
    if !staged && !worktree {
        worktree = true;
    }
    if ours && theirs {
        return Err(usage_error(
            "--ours and --theirs are incompatible",
            RESTORE_USAGE,
        ));
    }
    let repo = Repository::discover()?;
    let root = require_worktree(&repo)?.to_path_buf();
    let mut index = repo.read_index()?;
    let source_entries = if let Some(name) = source {
        let tree = ori_core::revision::resolve(&repo, &format!("{name}^{{tree}}"))?;
        repo.read_tree_entries(&tree.to_hex())?
    } else if staged || ours || theirs {
        repo.read_tree_entries("HEAD").unwrap_or_default()
    } else {
        Vec::new()
    };
    let source_map = entry_map(&source_entries);
    let selected = select_paths(&repo, &root, &paths, &index.entries)?;
    if parsed.value("pathspec-from-file").is_some() && selected.is_empty() {
        return Err(Error::Exit(
            1,
            format!(
                "error: pathspec '{}' did not match any file(s) known to git",
                quote_pathspec(os_bytes(paths[0].as_os_str()))
            ),
        ));
    }
    let mut updated_from_index = 0;
    let mut write_index = staged;
    for path in selected {
        let mut entry = if ours || theirs {
            index
                .entries
                .iter()
                .find(|e| e.path == path && e.stage() == if ours { 2 } else { 3 })
                .cloned()
        } else if staged || source_map.contains_key(&path) {
            source_map.get(&path).cloned()
        } else {
            index.find(&path, 0).cloned()
        };
        if (ours || theirs) && entry.is_some() {
            updated_from_index += 1;
        }
        if staged {
            index.entries.retain(|e| e.path != path);
            if let Some(e) = entry.clone() {
                index.insert(e)?;
            }
        }
        if worktree {
            let absolute = worktree_path(&root, &path);
            if let Some(e) = entry.take() {
                prepare_worktree_path(&root, &absolute)?;
                let object = repo.read_object(&e.oid)?;
                let content = repo.convert_worktree_content(
                    &e.path,
                    &object.data,
                    WorktreeConversion::Smudge,
                )?;
                checkout_blob(&absolute, &e, &content, true, true)?;
                if let Ok(metadata) = fs::symlink_metadata(&absolute)
                    && let Some(index_entry) = index
                        .entries
                        .iter_mut()
                        .find(|candidate| candidate.path == path && candidate.stage() == 0)
                    && index_entry.oid == e.oid
                    && index_entry.mode == e.mode
                {
                    apply_stat(index_entry, &metadata);
                    write_index = true;
                }
            } else if ((!ours && !theirs) || parsed.boolean("overlay") == Some(false))
                && (absolute.is_file()
                    || fs::symlink_metadata(&absolute).is_ok_and(|m| m.file_type().is_symlink()))
            {
                fs::remove_file(absolute)?;
            }
        }
    }
    if write_index {
        repo.write_index(&index)?;
    }
    if (ours || theirs) && !parsed.is_set("quiet") && updated_from_index > 0 {
        let noun = if updated_from_index == 1 {
            "path"
        } else {
            "paths"
        };
        feedback(
            true,
            &format!("Updated {updated_from_index} {noun} from the index"),
        );
    }
    Ok(())
}

fn read_pathspec_file(file: &OsStr, nul: bool) -> Result<Vec<OsString>> {
    let data = if file == "-" {
        let mut bytes = Vec::new();
        std::io::stdin().read_to_end(&mut bytes)?;
        bytes
    } else {
        fs::read(file).map_err(|error| Error::fatal(error.to_string()))?
    };
    let delimiter = if nul { 0 } else { b'\n' };
    data.split(|byte| *byte == delimiter)
        .filter(|path| !path.is_empty())
        .map(|path| {
            let mut path = path.to_vec();
            if !nul && path.last() == Some(&b'\r') {
                path.pop();
            }
            let path = if nul { path } else { unquote_pathspec(&path)? };
            Ok(os_string_from_bytes(path))
        })
        .collect()
}

fn os_string_from_bytes(path: Vec<u8>) -> OsString {
    #[cfg(unix)]
    {
        OsString::from_vec(path)
    }
    #[cfg(not(unix))]
    {
        OsString::from(String::from_utf8_lossy(&path).into_owned())
    }
}

fn unquote_pathspec(path: &[u8]) -> Result<Vec<u8>> {
    if path.first() != Some(&b'"') {
        return Ok(path.to_vec());
    }
    if path.last() != Some(&b'"') || path.len() < 2 {
        return Err(Error::fatal("failed to unquote pathspec from file"));
    }
    let mut out = Vec::new();
    let mut index = 1;
    while index + 1 < path.len() {
        if path[index] != b'\\' {
            out.push(path[index]);
            index += 1;
            continue;
        }
        index += 1;
        let escaped = *path
            .get(index)
            .ok_or_else(|| Error::fatal("failed to unquote pathspec from file"))?;
        if escaped.is_ascii_digit() {
            let mut value = 0_u8;
            let mut digits = 0;
            while digits < 3 && path.get(index).is_some_and(u8::is_ascii_digit) {
                value = value
                    .wrapping_mul(8)
                    .wrapping_add(path[index].wrapping_sub(b'0'));
                index += 1;
                digits += 1;
            }
            out.push(value);
        } else {
            out.push(match escaped {
                b'a' => 0x07,
                b'b' => 0x08,
                b't' => b'\t',
                b'n' => b'\n',
                b'v' => 0x0b,
                b'f' => 0x0c,
                b'r' => b'\r',
                b'"' => b'"',
                b'\\' => b'\\',
                _ => return Err(Error::fatal("failed to unquote pathspec from file")),
            });
            index += 1;
        }
    }
    Ok(out)
}

fn quote_pathspec(path: &[u8]) -> String {
    String::from_utf8_lossy(path).into_owned()
}

fn reset_impl(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{RESET_USAGE}\n")));
    }
    let mut mode = "--mixed";
    for option in &parsed.options {
        if matches!(
            option.name.as_str(),
            "soft" | "mixed" | "hard" | "merge" | "keep"
        ) {
            mode = match option.name.as_str() {
                "soft" => "--soft",
                "hard" => "--hard",
                "merge" => "--merge",
                "keep" => "--keep",
                _ => "--mixed",
            };
        }
    }
    let quiet = parsed.is_set("quiet");
    let intent = parsed.is_set("intent-to-add");
    let pathspec_file_nul = parsed.is_set("pathspec-file-nul");
    let separator = parsed
        .ordered
        .iter()
        .position(|token| token == &ParsedToken::Argument(OsString::from("--")));
    let positionals = take_positionals(&parsed);
    let single_unseparated_argument =
        (separator.is_none() && positionals.len() == 1).then(|| positionals[0].clone());
    let (mut source, mut paths) = if let Some(separator) = separator {
        let before = parsed.ordered[..separator]
            .iter()
            .filter_map(|token| match token {
                ParsedToken::Argument(arg) => Some(arg.clone()),
                ParsedToken::Option(_) => None,
            })
            .collect::<Vec<_>>();
        let after = parsed.ordered[separator + 1..]
            .iter()
            .filter_map(|token| match token {
                ParsedToken::Argument(arg) => Some(arg.clone()),
                ParsedToken::Option(_) => None,
            })
            .collect::<Vec<_>>();
        (
            before.first().map(|arg| arg.to_string_lossy().into_owned()),
            before.into_iter().skip(1).chain(after).collect::<Vec<_>>(),
        )
    } else {
        (
            positionals
                .first()
                .map(|arg| arg.to_string_lossy().into_owned()),
            positionals.into_iter().skip(1).collect(),
        )
    };
    if let Some(file) = parsed.value("pathspec-from-file") {
        if !paths.is_empty() {
            return Err(Error::fatal(
                "'--pathspec-from-file' and pathspec arguments cannot be used together",
            ));
        }
        paths = read_pathspec_file(file, pathspec_file_nul)?;
    } else if pathspec_file_nul {
        return Err(Error::fatal(
            "the option '--pathspec-file-nul' requires '--pathspec-from-file'",
        ));
    }
    let repo = Repository::discover()?;
    let root = repo.worktree.clone();
    let mut index = repo.read_index()?;
    if paths.is_empty()
        && let Some(argument) = single_unseparated_argument
        && let Some(root) = root.as_deref()
        && let Some(name) = source.as_deref()
        && repo.read_tree_entries(name).is_err()
    {
        let selected = select_paths(&repo, root, std::slice::from_ref(&argument), &index.entries)?;
        let exists_in_worktree = selected
            .iter()
            .any(|path| fs::symlink_metadata(worktree_path(root, path)).is_ok());
        if exists_in_worktree {
            source = None;
            paths.push(argument);
        }
    }
    if !paths.is_empty() {
        let name = source.as_deref().unwrap_or("HEAD");
        let entries = repo.read_tree_entries(name)?;
        let map = entry_map(&entries);
        let selected = select_paths(
            &repo,
            root.as_deref()
                .ok_or("this operation must be run in a work tree")?,
            &paths,
            &index.entries,
        )?;
        for path in &selected {
            index.entries.retain(|e| e.path != *path);
            if let Some(e) = map.get(path) {
                index.insert(e.clone())?;
            }
        }
        if intent {
            index.version = index.version.max(3);
        }
        repo.write_index(&index)?;
        if !quiet {
            let snapshot = repo.status_snapshot("no", false)?;
            let unstaged = snapshot
                .items
                .into_iter()
                .filter(|item| selected.contains(&item.path) && item.worktree_status != ' ')
                .collect::<Vec<_>>();
            if !unstaged.is_empty() {
                println!("Unstaged changes after reset:");
                for item in unstaged {
                    let path = super::worktree::display_path_bytes(&item.path, true);
                    println!(
                        "{}\t{}",
                        item.worktree_status,
                        String::from_utf8_lossy(&path)
                    );
                }
            }
        }
        return Ok(());
    }
    if source.is_none()
        && mode == "--mixed"
        && ori_core::commit::head_branch(&repo).is_some()
        && repo.resolve_ref("HEAD").is_err()
    {
        index.entries.clear();
        repo.write_index(&index)?;
        return Ok(());
    }
    let target = ori_core::revision::resolve(
        &repo,
        &format!("{}^{{commit}}", source.as_deref().unwrap_or("HEAD")),
    )?;
    let old = repo.resolve_ref("HEAD").ok();
    if mode == "--soft" && index.entries.iter().any(|e| e.stage() != 0) {
        return Err(Error::fatal(
            "Cannot do a soft reset in the middle of a merge.",
        ));
    }
    if let Some(old) = old {
        write_lockfile(
            &repo.git_dir.join("ORIG_HEAD"),
            format!("{old}\n").as_bytes(),
        )?;
    }
    let config = Config::read_all(Some(&repo))?;
    let committer = build_reflog_identity(
        IdentityRole::Committer,
        |n| std::env::var(n).ok(),
        |k| config.value(k).map(str::to_owned),
        || {
            std::env::var("HOSTNAME")
                .ok()
                .or_else(|| Some("localhost".into()))
        },
    )?;
    repo.update_head(
        target,
        &committer,
        &format!("reset: moving to {}", source.as_deref().unwrap_or("HEAD")),
    )?;
    let entries = repo.read_tree_entries(&target.to_hex())?;
    if mode != "--soft" {
        if mode == "--hard" || mode == "--merge" || mode == "--keep" {
            let root = root
                .as_deref()
                .ok_or("this operation must be run in a work tree")?;
            checkout_tree(
                &repo,
                root,
                &index.entries,
                &entries,
                true,
                parsed.is_set("recurse-submodules"),
            )?;
        }
        index.entries = entries;
        if mode == "--hard" || mode == "--merge" || mode == "--keep" {
            refresh_stats(root.as_deref().unwrap(), &mut index);
        }
        repo.write_index(&index)?;
    }
    clear_reset_state(&repo)?;
    if parsed.is_set("recurse-submodules")
        && mode != "--soft"
        && let Some(root) = root.as_deref()
    {
        super::submodule::recurse_update(&repo, root, true, quiet)?;
    }
    if !quiet && mode == "--hard" {
        println!(
            "HEAD is now at {} {}",
            short_oid(target),
            commit_title(&repo, target)
        );
    }
    Ok(())
}

fn select_paths(
    repo: &Repository,
    root: &Path,
    paths: &[OsString],
    entries: &[IndexEntry],
) -> Result<Vec<Vec<u8>>> {
    let raw = paths
        .iter()
        .map(|p| os_bytes(p.as_os_str()).to_vec())
        .collect::<Vec<_>>();
    let cwd = std::env::current_dir()?;
    let prefix = cwd.strip_prefix(root).unwrap_or(Path::new("")).as_os_str();
    let spec = ori_core::pathspec::Pathspec::parse(
        &raw,
        os_bytes(prefix),
        os_bytes(root.as_os_str()),
        ori_core::pathspec::GlobalPathspecFlags::from_environment(),
    )?;
    let selected = entries
        .iter()
        .filter(|e| spec.match_path(&e.path, None).is_some())
        .map(|e| e.path.clone())
        .collect::<BTreeSet<_>>();
    let _ = repo;
    Ok(selected.into_iter().collect())
}
fn checkout_tree(
    repo: &Repository,
    root: &Path,
    old: &[IndexEntry],
    new: &[IndexEntry],
    force: bool,
    update_submodules: bool,
) -> Result<()> {
    let old_entries = old;
    let target_entries = new.to_vec();
    let mut old_map = entry_map(old_entries);
    for entry in old_entries.iter().filter(|entry| entry.stage() != 0) {
        old_map
            .entry(entry.path.clone())
            .or_insert_with(|| entry.clone());
    }
    let old = old_map;
    let new = entry_map(new);
    let mut keys = old
        .keys()
        .chain(new.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    keys.sort_by(|left, right| {
        is_gitattributes_path(right)
            .cmp(&is_gitattributes_path(left))
            .then_with(|| left.cmp(right))
    });
    for path in keys {
        if same_entry(old.get(path), new.get(path)) && !force {
            continue;
        }
        let abs = worktree_path(root, path);
        if let Some(entry) = new.get(path) {
            if entry.mode & 0o170000 == 0o160000 {
                if update_submodules {
                    super::submodule::checkout_existing(&abs, entry.oid, force)?;
                }
                continue;
            }
            prepare_worktree_path(root, &abs)?;
            let object = repo.read_object(&entry.oid)?;
            let content = repo.convert_worktree_content_with_index(
                &entry.path,
                &object.data,
                WorktreeConversion::Smudge,
                &target_entries,
            )?;
            checkout_blob(&abs, entry, &content, true, force)?;
        } else if old
            .get(path)
            .is_some_and(|entry| entry.mode & 0o170000 == 0o160000)
            && abs.is_dir()
            && fs::read_dir(&abs).is_ok_and(|mut entries| entries.next().is_none())
        {
            fs::remove_dir(&abs)?;
        } else {
            remove_worktree_file(root, &abs)?;
        }
    }
    Ok(())
}
fn checkout_orphan_start_point(
    repo: &Repository,
    root: &Path,
    old_entries: &[IndexEntry],
    target: ObjectId,
    force: bool,
) -> Result<()> {
    let target_entries = repo.read_tree_entries(&target.to_hex())?;
    let old_map = entry_map(old_entries);
    let new_map = entry_map(&target_entries);
    let index = repo.read_index()?;
    let index_map = entry_map(&index.entries);

    if !force {
        let status = repo.status_snapshot("all", false)?;
        let mut changed = status
            .items
            .iter()
            .filter(|item| {
                !item.untracked && (item.index_status != ' ' || item.worktree_status != ' ')
            })
            .map(|item| item.path.clone())
            .collect::<Vec<_>>();
        changed.sort();
        changed.dedup();
        if !changed.is_empty() {
            let mut message = String::from(
                "error: Your local changes to the following files would be overwritten by checkout:\n",
            );
            for path in changed {
                message.push_str(&format!("\t{}\n", String::from_utf8_lossy(&path)));
            }
            message.push_str(
                "Please commit your changes or stash them before you switch branches.\nAborting\n",
            );
            return Err(Error::Exit(1, message));
        }
        let mut blocked = new_map
            .iter()
            .filter(|(path, _)| {
                !old_map.contains_key(*path)
                    && !index_map.contains_key(*path)
                    && worktree_path_obstructed(
                        root,
                        &worktree_path(root, path),
                        &old_map,
                        &index_map,
                    )
            })
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        blocked.sort();
        blocked.dedup();
        if !blocked.is_empty() {
            let mut message = String::from(
                "error: The following untracked working tree files would be overwritten by checkout:\n",
            );
            for path in blocked {
                message.push_str(&format!("\t{}\n", String::from_utf8_lossy(&path)));
            }
            message.push_str("Please move or remove them before you switch branches.\nAborting\n");
            return Err(Error::Exit(1, message));
        }
    }

    let paths = old_map
        .keys()
        .chain(new_map.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    for path in paths {
        if same_entry(old_map.get(&path), new_map.get(&path)) {
            continue;
        }
        let absolute = worktree_path(root, &path);
        if let Some(entry) = new_map.get(&path) {
            prepare_worktree_path(root, &absolute)?;
            let object = repo.read_object(&entry.oid)?;
            let content = repo.convert_worktree_content_with_index(
                &entry.path,
                &object.data,
                WorktreeConversion::Smudge,
                &target_entries,
            )?;
            checkout_blob(&absolute, entry, &content, true, true)?;
        } else {
            remove_worktree_file(root, &absolute)?;
        }
    }

    let mut new_index = Index::new(index.version, repo.hash)?;
    new_index.entries = target_entries;
    refresh_stats(root, &mut new_index);
    repo.write_index(&new_index)?;
    Ok(())
}

fn worktree_path_obstructed(
    root: &Path,
    path: &Path,
    old: &BTreeMap<Vec<u8>, IndexEntry>,
    index: &BTreeMap<Vec<u8>, IndexEntry>,
) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let mut parent = root.to_path_buf();
    let mut relative_parent = Path::new("").to_path_buf();
    for component in relative.parent().into_iter().flat_map(Path::components) {
        parent.push(component);
        relative_parent.push(component);
        let Ok(metadata) = fs::symlink_metadata(&parent) else {
            return false;
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            let ancestor = os_bytes(relative_parent.as_os_str());
            return !old.contains_key(ancestor) && !index.contains_key(ancestor);
        }
    }
    let path = os_bytes(relative.as_os_str());
    let absolute = root.join(relative);
    let Ok(metadata) = fs::symlink_metadata(&absolute) else {
        return false;
    };
    if old.contains_key(path) || index.contains_key(path) {
        return false;
    }
    !metadata.is_dir() || !directory_contains_only_tracked_entries(&absolute, path, old, index)
}

fn directory_contains_only_tracked_entries(
    directory: &Path,
    prefix: &[u8],
    old: &BTreeMap<Vec<u8>, IndexEntry>,
    index: &BTreeMap<Vec<u8>, IndexEntry>,
) -> bool {
    let Ok(entries) = fs::read_dir(directory) else {
        return false;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        let mut path = prefix.to_vec();
        if !path.is_empty() {
            path.push(b'/');
        }
        path.extend_from_slice(os_bytes(&entry.file_name()));
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            return false;
        };
        if metadata.is_dir() && !metadata.file_type().is_symlink() {
            let is_gitlink = old
                .get(&path)
                .or_else(|| index.get(&path))
                .is_some_and(|entry| entry.mode & 0o170000 == 0o160000);
            if is_gitlink
                || !directory_contains_only_tracked_entries(&entry.path(), &path, old, index)
            {
                return false;
            }
        } else if !old.contains_key(&path) && !index.contains_key(&path) {
            return false;
        }
    }
    true
}

fn refresh_stats(root: &Path, index: &mut Index) {
    for entry in &mut index.entries {
        if let Ok(metadata) = fs::symlink_metadata(worktree_path(root, &entry.path)) {
            apply_stat(entry, &metadata);
        }
    }
}

fn is_gitattributes_path(path: &[u8]) -> bool {
    path == b".gitattributes" || path.ends_with(b"/.gitattributes")
}

fn entry_map(entries: &[IndexEntry]) -> BTreeMap<Vec<u8>, IndexEntry> {
    entries
        .iter()
        .filter(|e| e.stage() == 0)
        .map(|e| (e.path.clone(), e.clone()))
        .collect()
}
fn same_entry(a: Option<&IndexEntry>, b: Option<&IndexEntry>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.oid == b.oid && a.mode == b.mode,
        _ => false,
    }
}
fn short_oid(oid: ObjectId) -> String {
    oid.to_hex()[..7].to_owned()
}
fn commit_title(repo: &Repository, oid: ObjectId) -> String {
    repo.read_object(&oid)
        .ok()
        .and_then(|o| ori_core::object::typed::Commit::parse(&o.data, repo.hash).ok())
        .map(|c| {
            String::from_utf8_lossy(c.message.split(|b| *b == b'\n').next().unwrap_or_default())
                .into_owned()
        })
        .unwrap_or_default()
}
fn feedback(_checkout: bool, message: &str) {
    eprintln!("{message}");
}

fn usage_error(message: &str, usage: &str) -> Error {
    Error::Usage(format!("error: {message}\n{usage}"))
}
