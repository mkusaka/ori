use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::path::Path;

use ori_core::config::{Config, write_lockfile};
use ori_core::ident::{IdentityRole, build_identity};
use ori_core::index::{Index, IndexEntry};
use ori_core::repo::Repository;
use ori_core::worktree::{
    apply_stat, checkout_blob, entry_matches_worktree, os_bytes, require_worktree, worktree_path,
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
    Opt::string(None, "track", "mode", true, "set up tracking mode"),
    Opt::boolean(
        None,
        "merge",
        false,
        "perform a 3-way merge with the new branch",
    ),
    Opt::boolean(None, "patch", false, "select hunks interactively"),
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
    Opt::string(None, "track", "mode", true, "set up tracking mode"),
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
    let separator = parsed
        .ordered
        .iter()
        .position(|token| token == &ParsedToken::Argument(OsString::from("--")));
    let positionals = take_positionals(&parsed);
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
    path_args.options.retain(|option| option.name == "help");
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
    let repo = Repository::discover()?;
    let root = require_worktree(&repo)?.to_path_buf();
    let mut index = repo.read_index()?;
    let old_oid = repo.resolve_ref("HEAD").ok();
    let old_entries = repo.read_tree_entries("HEAD").unwrap_or_default();
    if let Some(name) = orphan {
        let tracked = index
            .entries
            .iter()
            .map(|e| e.path.clone())
            .collect::<BTreeSet<_>>();
        for path in tracked {
            let p = worktree_path(&root, &path);
            if p.is_file() || fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink()) {
                let _ = fs::remove_file(p);
            }
        }
        index.entries.clear();
        repo.write_index(&index)?;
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
    let default_start = old_oid
        .map(|oid| oid.to_hex())
        .unwrap_or_else(|| "HEAD".to_owned());
    let target = if create.is_some() {
        let startpoint = positionals.first().unwrap_or(&default_start);
        ori_core::revision::resolve(&repo, &format!("{startpoint}^{{commit}}"))?
    } else {
        ori_core::revision::resolve(&repo, &format!("{target_name}^{{commit}}"))?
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
            let local_staged = !same_entry(idx, old);
            let local_work = if let Some(entry) = idx {
                !entry_matches_worktree(entry, &worktree_path(&root, path), true, true)?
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
            if !old_map.contains_key(path)
                && !index_map.contains_key(path)
                && worktree_path(&root, path).exists()
            {
                return Err(Error::Exit(
                    1,
                    format!(
                        "error: The following untracked working tree files would be overwritten by checkout:\n\t{}\nPlease move or remove them before you switch branches.\nAborting\n",
                        String::from_utf8_lossy(path)
                    ),
                ));
            }
            let _ = entry;
        }
    }
    let changed = old_map
        .keys()
        .chain(new_map.keys())
        .collect::<BTreeSet<_>>();
    for path in changed {
        if same_entry(old_map.get(path), new_map.get(path)) {
            continue;
        }
        let absolute = worktree_path(&root, path);
        if let Some(entry) = new_map.get(path) {
            let object = repo.read_object(&entry.oid)?;
            checkout_blob(&absolute, entry, &object.data, true, true)?;
        } else if absolute.is_file()
            || fs::symlink_metadata(&absolute).is_ok_and(|m| m.file_type().is_symlink())
        {
            fs::remove_file(absolute)?;
        }
    }
    let mut new_index = Index::new(index.version, repo.hash)?;
    new_index.entries = target_entries;
    for (path, entry) in &index_map {
        if same_entry(old_map.get(path), new_map.get(path))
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
    }
    let branch_ref = if target_name.starts_with("refs/heads/") {
        target_name.clone()
    } else {
        format!("refs/heads/{target_name}")
    };
    let detach_target =
        detach || (create.is_none() && repo.resolve_ref(&branch_ref).ok() != Some(target));
    if detach_target {
        repo.set_detached_head(target)?;
    } else if let Some((name, _)) = &create {
        repo.set_symbolic_head(&format!("refs/heads/{name}"))?;
    } else {
        repo.set_symbolic_head(&format!("refs/heads/{target_name}"))?;
    }
    if !quiet {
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
    let paths = take_positionals(&parsed);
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
        if staged {
            index.entries.retain(|e| e.path != path);
            if let Some(e) = entry.clone() {
                index.insert(e)?;
            }
        }
        if worktree {
            let absolute = worktree_path(&root, &path);
            if let Some(e) = entry.take() {
                let object = repo.read_object(&e.oid)?;
                checkout_blob(&absolute, &e, &object.data, true, true)?;
            } else if absolute.is_file()
                || fs::symlink_metadata(&absolute).is_ok_and(|m| m.file_type().is_symlink())
            {
                fs::remove_file(absolute)?;
            }
        }
    }
    if staged {
        repo.write_index(&index)?;
    }
    Ok(())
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
    let mut paths = Vec::new();
    if let Some(file) = parsed.value("pathspec-from-file") {
        let data = if file == "-" {
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut std::io::stdin(), &mut bytes)?;
            bytes
        } else {
            fs::read(file).map_err(|error| Error::fatal(error.to_string()))?
        };
        let delimiter = if pathspec_file_nul { 0 } else { b'\n' };
        paths.extend(
            data.split(|byte| *byte == delimiter)
                .filter(|path| !path.is_empty())
                .map(|path| OsString::from(String::from_utf8_lossy(path).into_owned())),
        );
    }
    let positionals = take_positionals(&parsed);
    let source = positionals
        .first()
        .map(|arg| arg.to_string_lossy().into_owned());
    paths.extend(positionals.into_iter().skip(1));
    let repo = Repository::discover()?;
    let root = repo.worktree.clone();
    let mut index = repo.read_index()?;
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
        for path in selected {
            index.entries.retain(|e| e.path != path);
            if let Some(e) = map.get(&path) {
                index.insert(e.clone())?;
            }
        }
        if intent {
            index.version = index.version.max(3);
        }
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
    let committer = build_identity(
        IdentityRole::Committer,
        |n| std::env::var(n).ok(),
        |k| config.value(k).map(str::to_owned),
        || None,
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
            checkout_tree(&repo, root, &index.entries, &entries, true)?;
        }
        index.entries = entries;
        if mode == "--hard" || mode == "--merge" || mode == "--keep" {
            refresh_stats(root.as_deref().unwrap(), &mut index);
        }
        repo.write_index(&index)?;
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
) -> Result<()> {
    let old = entry_map(old);
    let new = entry_map(new);
    let keys = old.keys().chain(new.keys()).collect::<BTreeSet<_>>();
    for path in keys {
        if same_entry(old.get(path), new.get(path)) && !force {
            continue;
        }
        let abs = worktree_path(root, path);
        if let Some(entry) = new.get(path) {
            let object = repo.read_object(&entry.oid)?;
            checkout_blob(&abs, entry, &object.data, true, force)?;
        } else if abs.is_file()
            || fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_symlink())
        {
            fs::remove_file(abs)?;
        }
    }
    Ok(())
}
fn refresh_stats(root: &Path, index: &mut Index) {
    for entry in &mut index.entries {
        if let Ok(metadata) = fs::symlink_metadata(worktree_path(root, &entry.path)) {
            apply_stat(entry, &metadata);
        }
    }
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
fn feedback(checkout: bool, message: &str) {
    if checkout {
        println!("{message}");
    } else {
        eprintln!("{message}");
    }
}

fn usage_error(message: &str, usage: &str) -> Error {
    Error::Usage(format!("error: {message}\n{usage}"))
}
