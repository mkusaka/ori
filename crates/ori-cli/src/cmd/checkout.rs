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

const CHECKOUT_USAGE: &str = "usage: git checkout [<options>] <branch>\n   or: git checkout [<options>] [<branch>] -- <file>...";
const SWITCH_USAGE: &str = "usage: git switch [<options>] [<branch>]";
const RESTORE_USAGE: &str =
    "usage: git restore [<options>] [--source=<tree-ish>] [--] <pathspec>...";
const RESET_USAGE: &str = "usage: git reset [<mode>] [<commit>]";

pub fn switch(args: &[OsString]) -> Result<()> {
    switch_impl(args, false)
}
pub fn checkout(args: &[OsString]) -> Result<()> {
    if args.iter().any(|arg| arg == "--") {
        return restore_paths(args);
    }
    if args.len() >= 2 && !args[0].to_string_lossy().starts_with('-') {
        let mut path_args = vec![args[0].clone(), OsString::from("--")];
        path_args.extend_from_slice(&args[1..]);
        return restore_paths(&path_args);
    }
    if args.len() == 1 && !args[0].to_string_lossy().starts_with('-') {
        let repo = Repository::discover()?;
        let revision = format!("{}^{{commit}}", args[0].to_string_lossy());
        if ori_core::revision::resolve(&repo, &revision).is_err() {
            return restore_paths(&[OsString::from("--"), args[0].clone()]);
        }
    }
    switch_impl(args, true)
}
pub fn restore(args: &[OsString]) -> Result<()> {
    restore_impl(args)
}
pub fn reset(args: &[OsString]) -> Result<()> {
    reset_impl(args)
}

fn switch_impl(args: &[OsString], checkout: bool) -> Result<()> {
    let usage = if checkout {
        CHECKOUT_USAGE
    } else {
        SWITCH_USAGE
    };
    let mut create = None::<(String, bool)>;
    let mut detach = false;
    let mut orphan = None;
    let mut force = false;
    let mut quiet = false;
    let mut positionals = Vec::<String>::new();
    let mut end = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].to_string_lossy();
        if end {
            positionals.push(a.into_owned());
            i += 1;
            continue;
        }
        if a == "--" {
            end = true;
            i += 1;
            continue;
        }
        match a.as_ref() {
            "-c" | "--create" => {
                i += 1;
                create = Some((
                    args.get(i)
                        .ok_or_else(|| usage_error("-c requires a branch", usage))?
                        .to_string_lossy()
                        .into_owned(),
                    false,
                ));
            }
            "-C" | "--force-create" => {
                i += 1;
                create = Some((
                    args.get(i)
                        .ok_or_else(|| usage_error("-C requires a branch", usage))?
                        .to_string_lossy()
                        .into_owned(),
                    true,
                ));
            }
            "-b" => {
                i += 1;
                create = Some((
                    args.get(i)
                        .ok_or_else(|| usage_error("-b requires a branch", usage))?
                        .to_string_lossy()
                        .into_owned(),
                    false,
                ));
            }
            "-B" => {
                i += 1;
                create = Some((
                    args.get(i)
                        .ok_or_else(|| usage_error("-B requires a branch", usage))?
                        .to_string_lossy()
                        .into_owned(),
                    true,
                ));
            }
            "--detach" | "-d" => detach = true,
            "--orphan" => {
                i += 1;
                orphan = Some(
                    args.get(i)
                        .ok_or_else(|| usage_error("--orphan requires a branch", usage))?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "-f" | "--force" | "--discard-changes" => force = true,
            "-q" | "--quiet" => quiet = true,
            "--no-guess"
            | "--guess"
            | "--progress"
            | "--no-progress"
            | "--ignore-other-worktrees" => {}
            "-h" | "--help" => return Err(Error::UsageHelp(format!("{usage}\n"))),
            "--" => end = true,
            _ if a.starts_with('-') => {
                return Err(usage_error(&format!("unknown option `{a}'"), usage));
            }
            _ => positionals.push(a.into_owned()),
        }
        i += 1;
    }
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

fn restore_paths(args: &[OsString]) -> Result<()> {
    let separator = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let before = &args[..separator];
    let paths = if separator < args.len() {
        args[separator + 1..].to_vec()
    } else {
        Vec::new()
    };
    if paths.is_empty() {
        return Err(usage_error("pathspec required", CHECKOUT_USAGE));
    }
    let mut restore_args = vec![OsString::from("--worktree")];
    if let Some(source) = before
        .iter()
        .find(|arg| !arg.to_string_lossy().starts_with('-'))
    {
        restore_args.push(OsString::from("--staged"));
        restore_args.push(OsString::from(format!(
            "--source={}",
            source.to_string_lossy()
        )));
    }
    restore_args.extend(paths);
    restore_impl(&restore_args)
}
fn restore_impl(args: &[OsString]) -> Result<()> {
    let mut source = None::<String>;
    let mut staged = false;
    let mut worktree = false;
    let mut ours = false;
    let mut theirs = false;
    let mut paths = Vec::new();
    let mut end = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].to_string_lossy();
        if end {
            paths.push(args[i].clone());
            i += 1;
            continue;
        }
        if a == "--" {
            end = true;
            i += 1;
            continue;
        }
        match a.as_ref() {
            "--staged" => staged = true,
            "--worktree" => worktree = true,
            "--ours" => ours = true,
            "--theirs" => theirs = true,
            "-q" | "--quiet" | "--progress" | "--no-progress" => {}
            "--source" => {
                i += 1;
                source = Some(
                    args.get(i)
                        .ok_or_else(|| usage_error("--source requires a value", RESTORE_USAGE))?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "-h" | "--help" => return Err(Error::UsageHelp(format!("{RESTORE_USAGE}\n"))),
            _ if a.starts_with("--source=") => source = Some(a[9..].to_owned()),
            _ if a.starts_with('-') => {
                return Err(usage_error(
                    &format!("unknown option `{a}'",),
                    RESTORE_USAGE,
                ));
            }
            _ => paths.push(args[i].clone()),
        }
        i += 1;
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

fn reset_impl(args: &[OsString]) -> Result<()> {
    let mut mode = "--mixed";
    let mut quiet = false;
    let mut intent = false;
    let mut source = None::<String>;
    let mut paths = Vec::new();
    let mut end = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].to_string_lossy();
        if end {
            paths.push(args[i].clone());
            i += 1;
            continue;
        }
        if a == "--" {
            end = true;
            i += 1;
            continue;
        }
        match a.as_ref() {
            "--soft" | "--mixed" | "--hard" | "--merge" | "--keep" => {
                mode = Box::leak(a.into_owned().into_boxed_str())
            }
            "-q" | "--quiet" => quiet = true,
            "-N" => intent = true,
            "--refresh" | "--no-refresh" => {}
            "--pathspec-file-nul" => {}
            "--pathspec-from-file" => {
                i += 1;
                let f = args.get(i).ok_or_else(|| {
                    usage_error("--pathspec-from-file requires a value", RESET_USAGE)
                })?;
                let data = if f == "-" {
                    let mut b = Vec::new();
                    std::io::Read::read_to_end(&mut std::io::stdin(), &mut b)?;
                    b
                } else {
                    fs::read(f)?
                };
                paths.extend(
                    data.split(|b| *b == b'\n')
                        .filter(|p| !p.is_empty())
                        .map(|p| OsString::from(String::from_utf8_lossy(p).into_owned())),
                );
            }
            "-h" | "--help" => return Err(Error::UsageHelp(format!("{RESET_USAGE}\n"))),
            _ if a.starts_with("--pathspec-from-file=") => {
                let p = &a[21..];
                let data = fs::read(p).map_err(|e| Error::fatal(e.to_string()))?;
                paths.extend(
                    data.split(|b| *b == b'\n')
                        .filter(|p| !p.is_empty())
                        .map(|p| OsString::from(String::from_utf8_lossy(p).into_owned())),
                );
            }
            _ if a.starts_with('-') => {
                return Err(usage_error(&format!("unknown option `{a}'"), RESET_USAGE));
            }
            _ => {
                if source.replace(a.into_owned()).is_some() {
                    paths.push(args[i].clone());
                }
            }
        }
        i += 1;
    }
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
