use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use ori_core::attributes::{
    AttributeFileProvider, AttributeOptions, AttributeValue, all_attributes, check_attributes,
};
use ori_core::config::{Config, is_true};
use ori_core::ignore::{IgnoreFileProvider, IgnoreOptions, check_ignore as ignore_match};
use ori_core::index::{EntryFlags, Index, IndexEntry};
use ori_core::object::{GitObject, ObjectKind};
use ori_core::pathspec::{GlobalPathspecFlags, Pathspec};
use ori_core::repo::Repository;
use ori_core::walk::{
    DirectoryMode, EntryKind, WalkOptions, collapse_worktree_entries, walk_worktree,
};
use ori_core::worktree::{
    WorktreeConversion, apply_stat, checkout_blob, entry_matches_worktree_with_conversion,
    os_bytes, read_worktree_file, regular_mode, require_worktree, worktree_path,
};
use ori_core::{Error, ObjectId, Result};

const ADD_USAGE: &str = "usage: git add [--verbose | -v] [--dry-run | -n] [--force | -f] [--all | -A | --update | -u] [--intent-to-add | -N] [--ignore-errors] [--ignore-missing] [--renormalize] [--refresh] [--chmod=(+|-)x] [--] <pathspec>...";
const UPDATE_USAGE: &str = "usage: git update-index [--add] [--remove | --force-remove] [--refresh] [--ignore-missing] [--cacheinfo <mode>,<object>,<path>] [--chmod=(+|-)x] [--[no-]assume-unchanged] [--[no-]skip-worktree] [--info-only] [--index-info] [-z] [--stdin] [--index-version <n>] [--show-index-version] [--split-index] [--] [<file>...]";
const LS_USAGE: &str = "usage: git ls-files [<options>] [<file>...]";
const RM_USAGE: &str = "usage: git rm [-f | --force] [-n] [-r] [--cached] [--ignore-unmatch] [--quiet] [--] <pathspec>...";
const MV_USAGE: &str = "usage: git mv [-v] [-f] [-n] [-k] <source> <destination>";
const READ_TREE_USAGE: &str = "usage: git read-tree [(-m [--trivial] [--aggressive] | --reset | --prefix=<prefix>) [-u | -i]] [--empty | <tree-ish>...]";
const CHECKOUT_USAGE: &str = "usage: git checkout-index [-u] [-q] [-a] [-f] [-n] [--prefix=<string>] [--stage=<number>|all] [--temp] [--ignore-skip-worktree-bits] [-z] [--stdin] [--] [<file>...]";
static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

pub fn add(parsed: super::options::ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{ADD_USAGE}\n")));
    }
    let mut all = false;
    let mut ignore_removal = false;
    for option in &parsed.options {
        match option.name.as_str() {
            "all" => {
                all = !option.negated;
                ignore_removal = option.negated;
            }
            "ignore-removal" => {
                ignore_removal = !option.negated;
                all = false;
            }
            _ => (),
        }
    }
    let renormalize = parsed.is_set("renormalize");
    let update = parsed.is_set("update") || renormalize;
    let intent = parsed.is_set("intent-to-add");
    let force = parsed.is_set("force");
    let dry_run = parsed.is_set("dry-run");
    let ignore_missing = parsed.is_set("ignore-missing");
    let refresh = parsed.is_set("refresh");
    let verbose = parsed.is_set("verbose");
    let chmod = parsed
        .value("chmod")
        .map(|value| parse_chmod(&value.to_string_lossy()))
        .transpose()?;
    let paths = parsed.arguments;
    let repo = Repository::discover()?;
    let root = require_worktree(&repo)?.to_path_buf();
    let mut index = repo.read_index()?;
    if refresh {
        refresh_index(&repo, &root, &mut index, &paths, true, false)?;
        repo.write_index(&index)?;
        return Ok(());
    }
    if paths.is_empty() && !all && !update {
        return Err(Error::Exit(0, "Nothing specified, nothing added.\nhint: Maybe you wanted to say 'git add .'?\nhint: Disable this message with \"git config set advice.addEmptyPathspec false\"\n".into()));
    }
    let selected = select_pathspec(&repo, &paths, true)?;
    let cwd_prefix = std::env::current_dir()?
        .strip_prefix(&root)
        .unwrap_or(Path::new(""))
        .to_path_buf();
    // A pathspec also stages removals unless --ignore-removal says otherwise.
    let removals = all || !ignore_removal && !paths.is_empty();
    let mut candidates = BTreeSet::new();
    if removals || update || paths.is_empty() {
        for entry in &index.entries {
            if paths.is_empty() || selected.matches(&entry.path) {
                candidates.insert(entry.path.clone());
            }
        }
    }
    if !update {
        let walk_ignore = ignore_options(&repo)?;
        let walk_provider = FsProvider { root: root.clone() };
        let config = Config::read_all(Some(&repo))?;
        for entry in walk_worktree(
            &root,
            &index.entries,
            Some(&walk_provider),
            Some(&walk_ignore),
            WalkOptions {
                ignore_case: config
                    .value("core.ignorecase")
                    .map(is_true)
                    .unwrap_or(false),
                prune_ignored_directories: false,
                skip_git_entries: true,
                current_git_dir: Some(&repo.git_dir),
                ..WalkOptions::default()
            },
            warn_unreadable_directory,
        )? {
            if entry.kind != EntryKind::Directory && selected.matches(&entry.path) {
                candidates.insert(entry.path);
            }
        }
        for arg in &paths {
            let path = normalize_arg(arg.as_os_str());
            if !path.iter().any(|byte| matches!(byte, b'*' | b'?' | b'['))
                && !path.starts_with(b":(")
            {
                candidates.insert(path);
            }
        }
    }
    let mut gitlink_roots = index
        .entries
        .iter()
        .filter(|entry| entry.mode & 0o170000 == 0o160000)
        .map(|entry| entry.path.clone())
        .collect::<Vec<_>>();
    gitlink_roots.extend(candidates.iter().filter_map(|path| {
        if path.is_empty() || path == b"." {
            return None;
        }
        let absolute = worktree_path(&root, path);
        fs::metadata(&absolute)
            .ok()
            .filter(fs::Metadata::is_dir)
            .and_then(|_| Repository::open_worktree(&absolute).ok())
            .map(|_| path.clone())
    }));
    gitlink_roots.sort();
    gitlink_roots.dedup();
    for arg in &paths {
        let mut requested = normalize_arg(arg.as_os_str());
        if !cwd_prefix.as_os_str().is_empty() {
            let mut full = path_bytes(&cwd_prefix);
            full.push(b'/');
            full.extend_from_slice(&requested);
            requested = full;
        }
        if let Some(root) = gitlink_roots
            .iter()
            .find(|root| requested.starts_with(&[root.as_slice(), b"/"].concat()))
        {
            return Err(Error::fatal(format!(
                "Pathspec '{}' is in submodule '{}'",
                display_path(&requested),
                display_path(root)
            )));
        }
    }
    candidates.retain(|path| {
        !gitlink_roots
            .iter()
            .any(|root| path != root && path.starts_with(&[root.as_slice(), b"/"].concat()))
    });
    let ignored = ignore_options(&repo)?;
    let submodule_ignores = super::submodule::ignore_settings(&repo, &root)?;
    let ignore_provider = FsProvider { root: root.clone() };
    let file_mode = config_bool(&repo, "core.filemode", true)?;
    let symlinks = config_bool(&repo, "core.symlinks", true)?;
    let mut ignored_paths = Vec::new();
    let mut unmatched_paths = Vec::new();
    let mut dry_run_adds = Vec::new();
    for path in candidates {
        let absolute = worktree_path(&root, &path);
        let metadata = fs::symlink_metadata(&absolute);
        let tracked = index.entries.iter().any(|entry| entry.path == path);
        if metadata.is_err() {
            let is_ignored =
                !force && ignore_match(&ignore_provider, &path, false, &ignored).is_some();
            if is_ignored && ignore_missing {
                ignored_paths.push(path);
            } else if !ignore_missing && !(update || removals && tracked) {
                unmatched_paths.push(path);
            } else if (update || removals)
                && !index
                    .entries
                    .iter()
                    .any(|entry| entry.path == path && entry.flags.skip_worktree)
            {
                index.entries.retain(|entry| entry.path != path);
            }
            continue;
        }
        let is_dir = metadata.as_ref().is_ok_and(fs::Metadata::is_dir);
        if is_dir {
            if !path.is_empty()
                && path != b"."
                && let Ok(submodule) = Repository::open_worktree(&absolute)
            {
                let explicitly_selected = paths.iter().any(|arg| {
                    let requested = normalize_arg(arg.as_os_str());
                    let requested = if cwd_prefix.as_os_str().is_empty() {
                        requested
                    } else {
                        let mut full = path_bytes(&cwd_prefix);
                        full.push(b'/');
                        full.extend_from_slice(&requested);
                        full
                    };
                    requested == path
                });
                if (!force || !explicitly_selected)
                    && submodule_ignores
                        .get(&path)
                        .is_some_and(|ignore| ignore == "all")
                {
                    if std::env::var_os("GIT_TRACE").is_some() {
                        eprintln!(
                            "Skipping submodule due to ignore=all: {}",
                            display_path(&path)
                        );
                    }
                    continue;
                }
                let oid = submodule.resolve_ref("HEAD")?;
                let entry = gitlink_index_entry(
                    &path,
                    oid,
                    metadata.as_ref().expect("metadata checked above"),
                );
                index.entries.retain(|candidate| candidate.path != path);
                index.insert(entry.clone())?;
                if verbose {
                    println!("add '{}'", display_path(&path));
                }
            }
            continue;
        }
        if !force && !tracked && ignore_match(&ignore_provider, &path, false, &ignored).is_some() {
            ignored_paths.push(path);
            continue;
        }
        if dry_run {
            dry_run_adds.push(path);
            continue;
        }
        let (data, mut mode, metadata) = read_worktree_file(&absolute, file_mode, symlinks)?;
        let data = repo.convert_worktree_content(&path, &data, WorktreeConversion::Clean)?;
        if let Some(executable) = chmod {
            mode = regular_mode(executable);
        } else if let Some(old) = index.entries.iter().find(|entry| entry.path == path) {
            if !file_mode && old.mode & 0o170000 == 0o100000 && mode & 0o170000 == 0o100000 {
                mode = old.mode;
            }
            if old.mode & 0o170000 == 0o120000 && !symlinks {
                mode = old.mode;
            }
        }
        if intent {
            index.version = index.version.max(3);
        }
        let oid = if intent {
            GitObject {
                kind: ObjectKind::Blob,
                data: Vec::new(),
            }
            .oid(repo.hash)
        } else {
            repo.write_object(&GitObject {
                kind: ObjectKind::Blob,
                data,
            })?
        };
        let mut entry = IndexEntry {
            ctime_seconds: 0,
            ctime_nanoseconds: 0,
            mtime_seconds: 0,
            mtime_nanoseconds: 0,
            dev: 0,
            ino: 0,
            mode,
            uid: 0,
            gid: 0,
            size: 0,
            oid,
            flags: EntryFlags {
                extended: intent,
                intent_to_add: intent,
                ..EntryFlags::default()
            },
            path: path.clone(),
        };
        apply_stat(&mut entry, &metadata);
        if let Some(old) = index.entries.iter().find(|entry| entry.path == path) {
            entry.flags.assume_valid = old.flags.assume_valid;
            entry.flags.skip_worktree = old.flags.skip_worktree;
            entry.flags.extended |= old.flags.extended;
        }
        index.entries.retain(|candidate| candidate.path != path);
        index.insert(entry)?;
        if verbose {
            println!("add '{}'", display_path(&path));
        }
    }
    if !unmatched_paths.is_empty() {
        return Err(Error::fatal(format!(
            "pathspec '{}' did not match any files",
            display_path(&unmatched_paths[0])
        )));
    }
    for path in dry_run_adds {
        println!("add '{}'", display_path(&path));
    }
    if !ignored_paths.is_empty() {
        return Err(Error::Exit(
            1,
            format!(
                "The following paths are ignored by one of your .gitignore files:\n{}\nhint: Use -f if you really want to add them.\nhint: Disable this message with \"git config set advice.addIgnoredFile false\"\n",
                ignored_paths
                    .iter()
                    .map(|path| display_path(path))
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
        ));
    }
    if !dry_run {
        repo.write_index(&index)?;
    }
    let _ = ignore_missing;
    Ok(())
}

pub fn update_index(parsed: super::options::ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{UPDATE_USAGE}\n")));
    }
    let add = parsed.is_set("add");
    let force_remove = parsed.is_set("force-remove");
    let remove = force_remove || parsed.is_set("remove");
    let refresh = parsed.is_set("refresh") || parsed.is_set("really-refresh");
    let really_refresh = parsed.is_set("really-refresh");
    let ignore_missing = parsed.is_set("ignore-missing");
    let index_info = parsed.is_set("index-info");
    let _stdin = parsed.is_set("stdin");
    let nul = parsed.is_set("z");
    let info_only = parsed.is_set("info-only");
    let assume = parsed.boolean("assume-unchanged");
    let skip = parsed.boolean("skip-worktree");
    let verbose = parsed.is_set("verbose");
    let show_version = parsed.is_set("show-index-version");
    let version = parsed
        .value("index-version")
        .map(|value| parse_version(&value.to_string_lossy()))
        .transpose()?;
    let chmod_values = parsed.values("chmod");
    let chmod = chmod_values
        .last()
        .map(|value| parse_chmod(&value.to_string_lossy()))
        .transpose()?;
    let mut cacheinfo = Vec::new();
    let mut positional = Vec::new();
    let mut pending_cacheinfo = 0usize;
    for token in &parsed.ordered {
        match token {
            super::options::ParsedToken::Option(option) if option.name == "cacheinfo" => {
                let value = option
                    .value
                    .as_deref()
                    .ok_or_else(|| usage("--cacheinfo requires arguments", UPDATE_USAGE))?
                    .to_string_lossy()
                    .into_owned();
                if value.contains(',') {
                    cacheinfo.push(value);
                } else {
                    cacheinfo.push(value);
                    pending_cacheinfo = 2;
                }
            }
            super::options::ParsedToken::Argument(arg) if arg == "--" => {}
            super::options::ParsedToken::Argument(arg) if pending_cacheinfo > 0 => {
                if let Some(last) = cacheinfo.last_mut() {
                    last.push(',');
                    last.push_str(&arg.to_string_lossy());
                }
                pending_cacheinfo -= 1;
            }
            super::options::ParsedToken::Argument(arg) => positional.push(arg.clone()),
            _ => {}
        }
    }
    if pending_cacheinfo > 0 {
        return Err(usage(
            "--cacheinfo requires mode, object, and path",
            UPDATE_USAGE,
        ));
    }
    let mut chmod_by_path = Vec::new();
    let mut current_chmod = None;
    for token in &parsed.ordered {
        match token {
            super::options::ParsedToken::Option(option) if option.name == "chmod" => {
                current_chmod = option
                    .value
                    .as_deref()
                    .map(|value| parse_chmod(&value.to_string_lossy()))
                    .transpose()?;
            }
            super::options::ParsedToken::Option(option) if option.name == "cacheinfo" => {
                current_chmod = None;
            }
            super::options::ParsedToken::Argument(arg) if arg == "--" => current_chmod = None,
            super::options::ParsedToken::Argument(arg) => {
                if let Some(value) = current_chmod {
                    chmod_by_path.push((normalize_arg(arg), value));
                }
            }
            _ => {}
        }
    }
    let repo = Repository::discover()?;
    let root = repo.worktree.clone().unwrap_or(env::current_dir()?);
    let mut index = repo.read_index()?;
    let old_version = index.version;
    if show_version {
        println!("{}", index.version);
        return Ok(());
    }
    if let Some(version) = version {
        index.version = version;
        if verbose {
            println!("index-version: was {old_version}, set to {version}");
        }
    }
    if skip == Some(true) {
        index.version = index.version.max(3);
    }
    if !cacheinfo.is_empty() {
        for item in cacheinfo {
            let fields: Vec<&str> = item.split(',').collect();
            let (mode, oid, path) = match fields.as_slice() {
                [mode, oid, path] => (*mode, *oid, *path),
                [_mode, _oid] => {
                    return Err(usage(
                        "--cacheinfo requires mode, object, and path",
                        UPDATE_USAGE,
                    ));
                }
                _ => {
                    return Err(usage(
                        "--cacheinfo requires mode, object, and path",
                        UPDATE_USAGE,
                    ));
                }
            };
            if verbose {
                println!("add '{path}'");
            }
            insert_cacheinfo(&repo, &mut index, mode, oid, path, add)?;
        }
    }
    if index_info {
        let mut data = Vec::new();
        io::stdin().read_to_end(&mut data)?;
        parse_index_info(&repo, &mut index, &data, nul)?;
    } else if assume.is_some() || skip.is_some() {
        let selected = select_pathspec(&repo, &positional, false)?;
        for entry in &mut index.entries {
            if selected.matches(&entry.path) {
                if let Some(value) = assume {
                    entry.flags.assume_valid = value;
                }
                if let Some(value) = skip {
                    if value {
                        entry.flags.extended = true;
                    }
                    entry.flags.skip_worktree = value;
                    if !value && !entry.flags.intent_to_add {
                        entry.flags.extended = false;
                    }
                }
            }
        }
    } else if refresh {
        refresh_index(
            &repo,
            &root,
            &mut index,
            &positional,
            ignore_missing,
            really_refresh,
        )?;
    } else if remove {
        for path in &positional {
            let p = normalize_arg(path);
            if force_remove || !worktree_path(&root, &p).exists() {
                index.entries.retain(|entry| entry.path != p);
            }
        }
    } else {
        let selected = select_pathspec(&repo, &positional, false)?;
        let file_mode = config_bool(&repo, "core.filemode", true)?;
        let symlinks = config_bool(&repo, "core.symlinks", true)?;
        for path in positional.drain(..) {
            let p = normalize_arg(&path);
            let absolute = worktree_path(&root, &p);
            if fs::symlink_metadata(&absolute).is_ok_and(|metadata| metadata.is_dir()) {
                if add
                    && !p.is_empty()
                    && p != b"."
                    && let Ok(submodule) = Repository::open_worktree(&absolute)
                {
                    let oid = submodule.resolve_ref("HEAD")?;
                    let metadata = fs::symlink_metadata(&absolute)?;
                    let entry = gitlink_index_entry(&p, oid, &metadata);
                    index.remove(&p, 0);
                    index.insert(entry.clone())?;
                    if verbose {
                        println!("add '{}'", display_path(&p));
                    }
                }
                continue;
            }
            if !absolute.exists() && fs::symlink_metadata(&absolute).is_err() {
                if ignore_missing {
                    continue;
                }
                return Err(Error::fatal(format!(
                    "'{}' is outside repository",
                    display_path(&p)
                )));
            }
            if !add && index.find(&p, 0).is_none() {
                return Err(Error::Exit(
                    128,
                    format!(
                        "error: {}: cannot add to the index - missing --add option?\nfatal: Unable to process path {}",
                        display_path(&p),
                        display_path(&p)
                    ),
                ));
            }
            let (data, mode, metadata) = read_worktree_file(&absolute, file_mode, symlinks)?;
            let data = repo.convert_worktree_content(&p, &data, WorktreeConversion::Clean)?;
            let blob = GitObject {
                kind: ObjectKind::Blob,
                data,
            };
            let oid = if info_only {
                blob.oid(repo.hash)
            } else {
                repo.write_object(&blob)?
            };
            let mut entry = IndexEntry {
                ctime_seconds: 0,
                ctime_nanoseconds: 0,
                mtime_seconds: 0,
                mtime_nanoseconds: 0,
                dev: 0,
                ino: 0,
                mode,
                uid: 0,
                gid: 0,
                size: 0,
                oid,
                flags: EntryFlags::default(),
                path: p.clone(),
            };
            apply_stat(&mut entry, &metadata);
            let path_chmod = chmod_by_path
                .iter()
                .rev()
                .find(|(path, _)| *path == p)
                .map(|(_, value)| *value)
                .or(chmod);
            if let Some(chmod) = path_chmod {
                entry.mode = regular_mode(chmod);
            }
            index.remove(&p, 0);
            index.insert(entry)?;
            if verbose {
                println!("add '{}'", display_path(&p));
                if let Some(chmod) = chmod_by_path
                    .iter()
                    .rev()
                    .find(|(path, _)| *path == p)
                    .map(|(_, value)| *value)
                {
                    println!(
                        "chmod {} '{}'",
                        if chmod { "+x" } else { "-x" },
                        display_path(&p)
                    );
                }
            }
        }
        let _ = selected;
    }
    repo.write_index(&index)
}

pub fn ls_files(parsed: super::options::ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{LS_USAGE}\n")));
    }
    let mut cached = parsed.is_set("cached");
    let deleted = parsed.is_set("deleted");
    let modified = parsed.is_set("modified");
    let others = parsed.is_set("others");
    let ignored = parsed.is_set("ignored");
    let stage = parsed.is_set("stage") || parsed.is_set("unmerged");
    let unmerged = parsed.is_set("unmerged");
    let killed = parsed.is_set("killed");
    let tags = parsed.is_set("tag") || parsed.is_set("verbose") || parsed.is_set("f");
    let verbose = parsed.is_set("verbose");
    let nul = parsed.is_set("z");
    let error_unmatch = parsed.is_set("error-unmatch");
    let full_name = parsed.is_set("full-name");
    let debug = parsed.is_set("debug");
    let directory = parsed.is_set("directory");
    let no_empty = parsed.is_set("no-empty-directory");
    let dedup = parsed.is_set("deduplicate");
    let format = parsed
        .value("format")
        .map(|value| value.to_string_lossy().into_owned());
    let abbrev = parsed.boolean("abbrev").map(|_| {
        parsed
            .value("abbrev")
            .and_then(|value| value.to_string_lossy().parse::<usize>().ok())
            .unwrap_or(7)
    });
    let exclude_standard = parsed.is_set("exclude-standard");
    let exclude = parsed
        .values("exclude")
        .into_iter()
        .map(|value| os_bytes(value).to_vec())
        .collect::<Vec<_>>();
    let exclude_from = parsed
        .values("exclude-from")
        .into_iter()
        .chain(parsed.values("exclude-per-directory"))
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    let eol = parsed.is_set("eol");
    let sparse = parsed.is_set("sparse");
    let with_tree = parsed
        .value("with-tree")
        .map(|value| value.to_string_lossy().into_owned());
    let paths = parsed.arguments;
    let repo = Repository::discover()?;
    let root = require_worktree(&repo)?.to_path_buf();
    let mut index = repo.read_index()?;
    if !sparse {
        if index
            .extensions
            .iter()
            .any(|extension| extension.signature() == *b"sdir")
            && !Config::read_all(Some(&repo))?
                .value("advice.sparseIndexExpanded")
                .is_some_and(|value| !is_true(value))
        {
            eprint!(
                "hint: The sparse index is expanding to a full index, a slow operation.\nhint: Your working directory likely has contents that are outside of\nhint: your sparse-checkout patterns. Use 'git sparse-checkout list' to\nhint: see your sparse-checkout definition and compare it to your working\nhint: directory contents. Cleaning up any merge conflicts or staged\nhint: changes before running 'git sparse-checkout clean' or 'git\nhint: sparse-checkout reapply' may assist in this cleanup.\nhint: Disable this message with \"git config set advice.sparseIndexExpanded false\"\n"
            );
        }
        index.entries = repo.expand_sparse_index_entries(&index)?;
    }
    let selected = select_pathspec(&repo, &paths, false)?;
    if !cached && !deleted && !modified && !others && !ignored && !stage && !unmerged && !killed {
        cached = true;
    }
    if ignored && !(cached || others) {
        return Err(usage("-i must be used with either -c or -o", LS_USAGE));
    }
    let mut output = Vec::<(Vec<u8>, Option<IndexEntry>, char)>::new();
    if cached || deleted || modified || unmerged || killed || stage || tags {
        for entry in &index.entries {
            if !selected.matches(&entry.path) {
                continue;
            }
            if unmerged && entry.stage() == 0 {
                continue;
            }
            if !unmerged && entry.stage() != 0 && !(stage || tags) {
                continue;
            }
            let inspect_worktree = deleted || modified || tags;
            let exists =
                inspect_worktree && fs::symlink_metadata(worktree_path(&root, &entry.path)).is_ok();
            let changed = exists
                && !entry_matches_worktree_with_conversion(
                    &repo,
                    entry,
                    &worktree_path(&root, &entry.path),
                    &entry.path,
                    true,
                    true,
                )?;
            if cached || stage || unmerged || tags {
                output.push((
                    entry.path.clone(),
                    Some(entry.clone()),
                    if entry.stage() != 0 {
                        'M'
                    } else if entry.flags.skip_worktree {
                        'S'
                    } else if !exists {
                        'R'
                    } else if changed {
                        'C'
                    } else {
                        'H'
                    },
                ));
            } else if (deleted && !exists) || (modified && (!exists || changed)) {
                output.push((
                    entry.path.clone(),
                    Some(entry.clone()),
                    if !exists { 'R' } else { 'C' },
                ));
            }
        }
    }
    if others || ignored {
        let mut ignore = ignore_options(&repo)?;
        ignore.command_line_patterns.extend(exclude);
        let provider = FsProvider { root: root.clone() };
        let config = Config::read_all(Some(&repo))?;
        let walked = walk_worktree(
            &root,
            &index.entries,
            Some(&provider),
            Some(&ignore),
            WalkOptions {
                ignore_case: config
                    .value("core.ignorecase")
                    .map(is_true)
                    .unwrap_or(false),
                prune_ignored_directories: !ignored,
                directory_mode: DirectoryMode::None,
                skip_git_entries: true,
                current_git_dir: Some(&repo.git_dir),
                include_empty_directories: false,
                measure_ignored_directory_contents: directory && no_empty,
            },
            warn_unreadable_directory,
        )?;
        let walked = if directory {
            collapse_worktree_entries(
                walked,
                DirectoryMode::UntrackedAndIgnored,
                !no_empty,
                |path| selected.matches(path),
            )
        } else {
            walked
        };
        for entry in walked {
            if entry.tracked
                || !selected.matches(&entry.path)
                || (ignored
                    && directory
                    && entry.path.rsplit(|byte| *byte == b'/').next() == Some(b".gitignore"))
            {
                continue;
            }
            let is_directory = entry.kind == EntryKind::Directory;
            if is_directory {
                if !directory
                    || (entry.empty && no_empty)
                    || (entry.ignored && entry.contains_tracked)
                {
                    continue;
                }
                if !entry.ignored && !entry.untracked && !entry.empty {
                    continue;
                }
            }
            if (others && !ignored && !entry.ignored && (entry.untracked || entry.empty))
                || (ignored && entry.ignored)
            {
                let mut path = entry.path;
                if matches!(entry.kind, EntryKind::Directory | EntryKind::Gitlink) {
                    path.push(b'/');
                }
                output.push((path, None, '?'));
            }
        }
        let _ = exclude_standard;
        let _ = exclude_from;
    }
    if error_unmatch {
        for path in &paths {
            let p = normalize_arg(path);
            if !index.entries.iter().any(|entry| {
                selected.matches(&entry.path)
                    && (entry.path == p || entry.path.starts_with(&[p.as_slice(), b"/"].concat()))
            }) {
                return Err(Error::Exit(
                    1,
                    format!(
                        "error: pathspec '{}' did not match any file(s) known to git\n",
                        display_path(&p)
                    ),
                ));
            }
        }
    }
    output.sort_by(|a, b| {
        a.0.cmp(&b.0).then(
            a.1.as_ref()
                .map(IndexEntry::stage)
                .cmp(&b.1.as_ref().map(IndexEntry::stage)),
        )
    });
    if dedup && !stage && !unmerged && !tags {
        output.dedup_by(|a, b| a.0 == b.0);
    }
    let mut out = Vec::new();
    for (path, entry, tag) in output {
        if let Some(fmt) = &format {
            if stage || others || killed || tags || eol {
                return Err(usage(
                    "--format cannot be combined with other output options",
                    LS_USAGE,
                ));
            }
            let e = entry.as_ref();
            let mut rendered = Vec::new();
            interpolate_format(fmt.as_bytes(), &mut rendered, |field| match field {
                "path" => path.clone(),
                "stage" => e
                    .map(|e| e.stage().to_string().into_bytes())
                    .unwrap_or_default(),
                "objectmode" => e
                    .map(|e| format!("{:06o}", e.mode).into_bytes())
                    .unwrap_or_default(),
                "objectname" => e.map(|e| e.oid.to_hex().into_bytes()).unwrap_or_default(),
                "objecttype" => b"blob".to_vec(),
                _ => Vec::new(),
            });
            out.extend_from_slice(&rendered);
            out.push(if nul { 0 } else { b'\n' });
        } else {
            if tags {
                out.push(
                    if entry.as_ref().is_some_and(|e| e.flags.assume_valid) && verbose {
                        tag.to_ascii_lowercase() as u8
                    } else {
                        tag as u8
                    },
                );
                out.push(b' ');
            }
            if let Some(entry) = entry {
                if stage || unmerged {
                    out.extend_from_slice(
                        format!(
                            "{:06o} {} {}\t",
                            entry.mode,
                            abbreviate(&entry.oid.to_hex(), abbrev),
                            entry.stage()
                        )
                        .as_bytes(),
                    );
                }
                out.extend_from_slice(&display_path_bytes(&path, !nul && !full_name));
                if debug {
                    out.extend_from_slice(format!("\n  ctime: {}:{}, mtime: {}:{}\n  dev: {}, ino: {}, uid: {}, gid: {}\n  size: {}, flags: {}\n", entry.ctime_seconds, entry.ctime_nanoseconds, entry.mtime_seconds, entry.mtime_nanoseconds, entry.dev, entry.ino, entry.uid, entry.gid, entry.size, u32::from(entry.flags.assume_valid)).as_bytes());
                }
            } else {
                out.extend_from_slice(&display_path_bytes(&path, !nul && !full_name));
            }
            out.push(if nul { 0 } else { b'\n' });
        }
    }
    let mut stdout = io::stdout().lock();
    stdout.write_all(&out)?;
    let _ = with_tree;
    Ok(())
}

pub fn write_tree(parsed: super::options::ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(
            "usage: git write-tree [--missing-ok] [--prefix=<prefix>/]\n".into(),
        ));
    }
    let missing_ok = parsed.is_set("missing-ok");
    let prefix = parsed
        .value("prefix")
        .map(|value| value.to_string_lossy().trim_end_matches('/').to_owned());
    let repo = Repository::discover()?;
    let index = repo.read_index()?;
    let selected = if let Some(prefix) = prefix {
        let prefix = prefix.as_bytes().to_vec();
        let mut selected = Index::new(index.version, repo.hash)?;
        selected.entries = index
            .entries
            .iter()
            .filter(|entry| entry.path.starts_with(&[prefix.as_slice(), b"/"].concat()))
            .cloned()
            .map(|mut entry| {
                entry.path = entry.path[prefix.len() + 1..].to_vec();
                entry
            })
            .collect();
        selected
    } else {
        index
    };
    println!("{}", repo.write_tree_from_index(&selected, missing_ok)?);
    Ok(())
}

pub fn read_tree(parsed: super::options::ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{READ_TREE_USAGE}\n")));
    }
    let merge = parsed.is_set("m") || parsed.is_set("reset");
    let reset = parsed.is_set("reset");
    let update = parsed.is_set("u");
    let ignore_worktree = parsed.is_set("i");
    let empty = parsed.is_set("empty");
    let prefix = parsed
        .value("prefix")
        .map(|value| value.to_string_lossy().into_owned());
    let names = parsed
        .arguments
        .iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    if names.len() > 3 || (empty && !names.is_empty()) {
        return Err(usage("invalid number of tree arguments", READ_TREE_USAGE));
    }
    let repo = Repository::discover()?;
    let root = repo.worktree.clone().unwrap_or(env::current_dir()?);
    let mut index = repo.read_index()?;
    let target = if empty {
        Vec::new()
    } else {
        repo.read_tree_entries(
            names
                .last()
                .ok_or_else(|| usage("tree-ish required", READ_TREE_USAGE))?,
        )?
    };
    let previous = index.entries.clone();
    if let Some(prefix) = prefix {
        if merge {
            return Err(usage(
                "--prefix cannot be combined with -m",
                READ_TREE_USAGE,
            ));
        }
        let prefix = prefix.trim_matches('/').as_bytes().to_vec();
        if index
            .entries
            .iter()
            .any(|e| e.path == prefix || e.path.starts_with(&[prefix.as_slice(), b"/"].concat()))
        {
            return Err(Error::fatal("prefix overlaps with existing entries"));
        }
        index.entries.extend(target.into_iter().map(|mut entry| {
            entry.path.splice(0..0, [prefix.as_slice(), b"/"].concat());
            entry
        }));
        index
            .entries
            .sort_by(|a, b| a.path.cmp(&b.path).then(a.stage().cmp(&b.stage())));
    } else if !merge || names.len() <= 1 {
        index.entries = target;
        if merge && names.len() == 1 {
            inherit_stat(&previous, &mut index.entries);
        }
    } else if names.len() == 2 {
        let old_tree = repo.read_tree_entries(&names[0])?;
        index.entries = merge_two_tree(
            &repo,
            &previous,
            &old_tree,
            &target,
            reset,
            ignore_worktree,
            &root,
        )?;
    } else {
        let base = repo.read_tree_entries(&names[0])?;
        let ours = repo.read_tree_entries(&names[1])?;
        let theirs = repo.read_tree_entries(&names[2])?;
        index.entries = merge_three_tree(&base, &ours, &theirs);
    }
    if update {
        let old = previous
            .iter()
            .map(|e| e.path.clone())
            .collect::<BTreeSet<_>>();
        let new = index
            .entries
            .iter()
            .filter(|e| e.stage() == 0)
            .map(|e| e.path.clone())
            .collect::<BTreeSet<_>>();
        for path in old.difference(&new) {
            let absolute = worktree_path(&root, path);
            if absolute.is_file()
                || fs::symlink_metadata(&absolute).is_ok_and(|m| m.file_type().is_symlink())
            {
                fs::remove_file(absolute)?;
            }
        }
        for entry in index.entries.iter().filter(|e| e.stage() == 0) {
            let object = repo.read_object(&entry.oid)?;
            let content = repo.convert_worktree_content(
                &entry.path,
                &object.data,
                WorktreeConversion::Smudge,
            )?;
            checkout_blob(
                &worktree_path(&root, &entry.path),
                entry,
                &content,
                true,
                reset,
            )?;
        }
    }
    repo.write_index(&index)
}

pub fn checkout_index(parsed: super::options::ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{CHECKOUT_USAGE}\n")));
    }
    let all = parsed.is_set("all");
    let force = parsed.is_set("force");
    let update = parsed.is_set("index");
    let quiet = parsed.is_set("quiet");
    let no_create = parsed.is_set("no-create");
    let stdin = parsed.is_set("stdin");
    let nul = parsed.is_set("z");
    let ignore_skip = parsed.is_set("ignore-skip-worktree-bits");
    let prefix = parsed
        .value("prefix")
        .map(|value| os_bytes(value).to_vec())
        .unwrap_or_default();
    let stage = parsed
        .value("stage")
        .map(|value| {
            let value = value.to_string_lossy();
            if value == "all" {
                Ok(None)
            } else {
                value
                    .parse::<u8>()
                    .map(Some)
                    .map_err(|_| usage("invalid stage", CHECKOUT_USAGE))
            }
        })
        .transpose()?;
    let mut temp = parsed.is_set("temp");
    let no_temp = parsed.is_set("no-temp");
    let mut paths = parsed.arguments;
    if stdin {
        let mut data = Vec::new();
        io::stdin().read_to_end(&mut data)?;
        paths.extend(
            split_records(&data, nul)
                .into_iter()
                .map(|bytes| os_string(&bytes)),
        );
    }
    if all && !paths.is_empty() {
        return Err(usage(
            "-a cannot be used with explicit filenames",
            CHECKOUT_USAGE,
        ));
    }
    let repo = Repository::discover()?;
    let root = repo.worktree.clone().unwrap_or(env::current_dir()?);
    let mut index = repo.read_index()?;
    let selected = select_pathspec(&repo, &paths, false)?;
    let symlinks = config_bool(&repo, "core.symlinks", true)?;
    if stage == Some(None) && no_temp {
        return Err(Error::fatal(
            "options '--stage=all' and '--no-temp' cannot be used together",
        ));
    }
    if stage == Some(None) {
        temp = true;
    }
    if stage == Some(None) {
        let mut groups = BTreeMap::<Vec<u8>, [Option<IndexEntry>; 3]>::new();
        for entry in &index.entries {
            if entry.stage() == 0
                || entry.stage() > 3
                || (!all && paths.is_empty())
                || (!all && !selected.matches(&entry.path))
                || (all && !checkout_in_prefix(&repo, &entry.path))
            {
                continue;
            }
            groups
                .entry(entry.path.clone())
                .or_insert_with(|| [None, None, None])[(entry.stage() - 1) as usize] =
                Some(entry.clone());
        }
        if !paths.is_empty()
            && !all
            && !index
                .entries
                .iter()
                .any(|entry| selected.matches(&entry.path))
        {
            return Err(Error::fatal(format!(
                "path '{}' is not in the cache",
                display_path(os_bytes(paths[0].as_os_str()))
            )));
        }
        for (path, stages) in groups {
            let mut names = [".".to_owned(), ".".to_owned(), ".".to_owned()];
            for (n, entry) in stages.iter().enumerate() {
                if let Some(entry) = entry {
                    let object = repo.read_object(&entry.oid).map_err(|_| {
                        Error::fatal(format!(
                            "unable to read sha1 file of {} ({})",
                            display_path(&path),
                            entry.oid
                        ))
                    })?;
                    let content = repo.convert_worktree_content(
                        &path,
                        &object.data,
                        WorktreeConversion::Smudge,
                    )?;
                    names[n] = create_checkout_temp(&root, &content)?;
                }
            }
            println!(
                "{} {} {}\t{}",
                names[0],
                names[1],
                names[2],
                checkout_display_path(&repo, &path)
            );
        }
        return Ok(());
    }
    let mut updated = false;
    for entry in &mut index.entries {
        if !all && paths.is_empty() {
            continue;
        }
        if !all && !selected.matches(&entry.path) {
            continue;
        }
        if all && !checkout_in_prefix(&repo, &entry.path) {
            continue;
        }
        if entry.flags.skip_worktree && !ignore_skip {
            continue;
        }
        if let Some(only) = stage.flatten()
            && entry.stage() != only
        {
            continue;
        }
        if entry.stage() != 0 && stage.is_none() {
            continue;
        }
        let path = if prefix.is_empty() {
            worktree_path(&root, &entry.path)
        } else {
            root.join(os_string(&prefix)).join(os_string(&entry.path))
        };
        if no_create && fs::symlink_metadata(&path).is_err() {
            continue;
        }
        let object = repo.read_object(&entry.oid).map_err(|_| {
            Error::fatal(format!(
                "unable to read sha1 file of {} ({})",
                display_path(&entry.path),
                entry.oid
            ))
        })?;
        let content =
            repo.convert_worktree_content(&entry.path, &object.data, WorktreeConversion::Smudge)?;
        if temp {
            let file = create_checkout_temp(&root, &content)?;
            println!("{}\t{}", file, checkout_display_path(&repo, &entry.path));
            continue;
        }
        if let Err(error) = checkout_blob(&path, entry, &content, symlinks, force) {
            if quiet {
                continue;
            }
            return Err(error);
        }
        if update {
            let metadata = fs::symlink_metadata(&path)?;
            apply_stat(entry, &metadata);
            updated = true;
        }
    }
    if updated {
        repo.write_index(&index)?;
    }
    Ok(())
}

fn checkout_in_prefix(repo: &Repository, path: &[u8]) -> bool {
    let Some(root) = repo.worktree.as_deref() else {
        return true;
    };
    let Ok(cwd) = env::current_dir() else {
        return true;
    };
    let Ok(prefix) = cwd.strip_prefix(root) else {
        return true;
    };
    let prefix_bytes = os_bytes(prefix.as_os_str());
    if prefix_bytes.is_empty() {
        return true;
    }
    let mut rooted_prefix = prefix_bytes.to_vec();
    rooted_prefix.push(b'/');
    path.starts_with(rooted_prefix.as_slice())
}

fn checkout_display_path(repo: &Repository, path: &[u8]) -> String {
    let Some(root) = repo.worktree.as_deref() else {
        return display_path(path);
    };
    let Ok(cwd) = env::current_dir() else {
        return display_path(path);
    };
    let Ok(prefix) = cwd.strip_prefix(root) else {
        return display_path(path);
    };
    let prefix_bytes = os_bytes(prefix.as_os_str());
    if prefix_bytes.is_empty() {
        return display_path(path);
    }
    let mut rooted_prefix = prefix_bytes.to_vec();
    rooted_prefix.push(b'/');
    if let Some(relative) = path.strip_prefix(rooted_prefix.as_slice()) {
        return display_path(relative);
    }
    let parents = prefix.components().count();
    let mut relative = b"../".repeat(parents);
    relative.extend_from_slice(path);
    display_path(&relative)
}

fn create_checkout_temp(root: &Path, data: &[u8]) -> Result<String> {
    loop {
        let number = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!(".merge_file_{}_{}", std::process::id(), number);
        let path = root.join(&name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(data)?;
                return Ok(name);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

pub fn check_ignore(parsed: super::options::ParsedArgs) -> Result<()> {
    let verbose = parsed.is_set("verbose");
    let quiet = parsed.is_set("quiet");
    let stdin = parsed.is_set("stdin");
    let nul = parsed.is_set("z");
    let nonmatch = parsed.is_set("non-matching");
    let no_index = parsed.is_set("no-index");
    let paths = parsed.arguments;
    if stdin && !paths.is_empty() {
        return Err(usage(
            "--stdin cannot be combined with path arguments",
            "usage: git check-ignore [<options>] <pathname>...",
        ));
    }
    if nul && !stdin {
        return Err(usage(
            "-z only makes sense with --stdin",
            "usage: git check-ignore [<options>] <pathname>...",
        ));
    }
    if quiet && !stdin && paths.len() != 1 {
        return Err(usage(
            "--quiet is only valid with a single pathname",
            "usage: git check-ignore [<options>] <pathname>...",
        ));
    }
    let repo = Repository::discover()?;
    let root = require_worktree(&repo)?;
    let index = repo.read_index()?;
    let provider = FsProvider {
        root: root.to_path_buf(),
    };
    let options = ignore_options(&repo)?;
    let prefix = env::current_dir()
        .ok()
        .and_then(|cwd| {
            cwd.strip_prefix(root)
                .ok()
                .map(|p| os_bytes(p.as_os_str()).to_vec())
        })
        .unwrap_or_default();
    let root_bytes = os_bytes(root.as_os_str()).to_vec();
    let mut any = false;
    let mut process_path = |arg: &OsStr| -> Result<()> {
        let typed = normalize_arg(arg);
        let full = ori_core::pathspec::prefix_path(os_bytes(arg), &prefix, &root_bytes)?;
        let is_dir = root
            .join(<OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&full))
            .is_dir();
        let tracked = index.entries.iter().any(|e| e.path == full);
        let result = if tracked && !no_index {
            None
        } else {
            ignore_match(&provider, &full, is_dir, &options)
        };
        let path = if arg.is_empty() { full.clone() } else { typed };
        let ignored = result.as_ref().is_some_and(|m| m.ignored);
        any |= ignored;
        if quiet {
            return Ok(());
        }
        let mut output = Vec::new();
        if let Some(m) = result.as_ref().filter(|m| m.ignored) {
            if verbose {
                if nul {
                    output.extend_from_slice(&m.source);
                    push_sep(&mut output, true);
                    output.extend_from_slice(m.line.to_string().as_bytes());
                    push_sep(&mut output, true);
                    output.extend_from_slice(&m.pattern);
                    push_sep(&mut output, true);
                    output.extend_from_slice(&display_path_bytes(&path, false));
                    push_sep(&mut output, true);
                } else {
                    output.extend_from_slice(&m.source);
                    output.push(b':');
                    output.extend_from_slice(m.line.to_string().as_bytes());
                    output.push(b':');
                    output.extend_from_slice(&m.pattern);
                    output.push(b'\t');
                    output.extend_from_slice(&display_path_bytes(&path, true));
                    output.push(b'\n');
                }
            } else {
                output.extend_from_slice(&display_path_bytes(&path, !nul));
                push_sep(&mut output, nul);
            }
        } else if nonmatch {
            if verbose {
                push_sep(&mut output, nul);
                push_sep(&mut output, nul);
                push_sep(&mut output, nul);
            }
            output.extend_from_slice(&display_path_bytes(&path, !nul));
            push_sep(&mut output, nul);
        }
        let mut stdout = io::stdout().lock();
        stdout.write_all(&output)?;
        stdout.flush()?;
        Ok(())
    };
    if stdin {
        let delimiter = if nul { 0 } else { b'\n' };
        let input = io::stdin();
        let mut input = input.lock();
        let mut record = Vec::new();
        loop {
            record.clear();
            let bytes = input.read_until(delimiter, &mut record)?;
            if bytes == 0 {
                break;
            }
            if record.last() == Some(&delimiter) {
                record.pop();
            }
            if !nul && record.last() == Some(&b'\r') {
                record.pop();
            }
            process_path(os_string(&record).as_os_str())?;
        }
    } else {
        for arg in paths {
            process_path(arg.as_os_str())?;
        }
    }
    if any {
        Ok(())
    } else {
        Err(Error::Exit(1, String::new()))
    }
}

pub fn check_attr(parsed: super::options::ParsedArgs) -> Result<()> {
    let all = parsed.is_set("all");
    let stdin = parsed.is_set("stdin");
    let nul = parsed.is_set("z");
    let separator = parsed.arguments.iter().position(|arg| arg == "--");
    let (mut attrs, mut paths) = if let Some(separator) = separator {
        (
            parsed.arguments[..separator]
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            parsed.arguments[separator + 1..].to_vec(),
        )
    } else {
        (
            parsed
                .arguments
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            Vec::new(),
        )
    };
    if separator.is_none() && !all && !stdin && !attrs.is_empty() {
        paths = attrs
            .split_off(attrs.len().saturating_sub(1))
            .into_iter()
            .map(OsString::from)
            .collect();
    }
    if stdin {
        if !paths.is_empty() {
            return Err(usage(
                "--stdin cannot be combined with explicit paths",
                "usage: git check-attr [-a | --all] [--stdin] [--] <attr>... <pathname>...",
            ));
        }
        let mut data = Vec::new();
        io::stdin().read_to_end(&mut data)?;
        paths = split_records(&data, nul)
            .into_iter()
            .map(|bytes| os_string(&bytes))
            .collect();
    }
    if (attrs.is_empty() && !all)
        || attrs.iter().any(String::is_empty)
        || (!stdin && paths.is_empty())
    {
        return Err(usage(
            "attribute and pathname are required",
            "usage: git check-attr [-a | --all] [--stdin] [--] <attr>... <pathname>...",
        ));
    }
    let repo = Repository::discover()?;
    let root = require_worktree(&repo)?;
    let provider = FsProvider {
        root: root.to_path_buf(),
    };
    let options = attribute_options(&repo)?;
    let names = attrs.iter().map(|v| v.as_bytes()).collect::<Vec<_>>();
    let mut out = Vec::new();
    for path in paths {
        let p = normalize_arg(path.as_os_str());
        let values = if all {
            all_attributes(&provider, &p, &options)
        } else {
            check_attributes(&provider, &p, &names, &options)
        };
        let ordered = if all {
            values.into_iter().collect::<Vec<_>>()
        } else {
            names
                .iter()
                .filter_map(|name| {
                    values
                        .get(*name)
                        .map(|value| ((*name).to_vec(), value.clone()))
                })
                .collect::<Vec<_>>()
        };
        for (name, value) in ordered {
            if nul {
                out.extend_from_slice(&display_path_bytes(&p, false));
                out.push(0);
                out.extend_from_slice(&name);
                out.push(0);
            } else {
                out.extend_from_slice(&display_path_bytes(&p, true));
                out.extend_from_slice(b": ");
                out.extend_from_slice(&name);
                out.extend_from_slice(b": ");
            }
            out.extend_from_slice(match value {
                AttributeValue::Unspecified => b"unspecified" as &[u8],
                AttributeValue::Set => b"set",
                AttributeValue::Unset => b"unset",
                AttributeValue::Value(ref v) => v,
            });
            out.push(if nul { 0 } else { b'\n' });
        }
    }
    io::stdout().write_all(&out)?;
    Ok(())
}

pub fn clean(parsed: super::options::ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!(
            "{}\n",
            "usage: git clean [-d] [-f] [-n] [-q] [-x | -X] [--] [<pathspec>...]"
        )));
    }
    let force = parsed.count("force");
    let dirs = parsed.is_set("d");
    let dry = parsed.is_set("dry-run");
    let quiet = parsed.is_set("quiet");
    let ignored_only = parsed.is_set("X");
    let include_ignored = parsed.is_set("x");
    let excludes = parsed
        .values("exclude")
        .into_iter()
        .map(|value| os_bytes(value).to_vec())
        .collect::<Vec<_>>();
    if parsed.is_set("interactive") {
        return Err(usage(
            "interactive mode is not supported",
            "usage: git clean [-d] [-f] [-n] [-q] [-x | -X] [--] [<pathspec>...]",
        ));
    }
    let paths = parsed.arguments;
    let repo = Repository::discover()?;
    let require_force = Config::read_all(Some(&repo))?
        .value("clean.requireForce")
        .is_none_or(is_true);
    if force == 0 && !dry && require_force {
        return Err(Error::fatal(
            "clean.requireForce is true and -f not given: refusing to clean",
        ));
    }
    let root = require_worktree(&repo)?;
    let index = repo.read_index()?;
    let mut options = ignore_options(&repo)?;
    options.command_line_patterns.extend(excludes);
    let provider = FsProvider {
        root: root.to_path_buf(),
    };
    let selected = select_pathspec(&repo, &paths, false)?;
    let config = Config::read_all(Some(&repo))?;
    let candidates = walk_worktree(
        root,
        &index.entries,
        Some(&provider),
        Some(&options),
        WalkOptions {
            ignore_case: config
                .value("core.ignorecase")
                .map(is_true)
                .unwrap_or(false),
            prune_ignored_directories: true,
            skip_git_entries: true,
            current_git_dir: Some(&repo.git_dir),
            ..WalkOptions::default()
        },
        warn_unreadable_directory,
    )?;
    let mut removals = BTreeSet::new();
    for entry in candidates {
        let path = entry.path;
        let is_dir = matches!(entry.kind, EntryKind::Directory | EntryKind::Gitlink);
        if entry.tracked || entry.contains_tracked {
            continue;
        }
        if entry.kind == EntryKind::Gitlink && force < 2 {
            continue;
        }
        if !paths.is_empty() && !selected.matches(&path) {
            continue;
        }
        if is_dir && !dirs && paths.is_empty() {
            continue;
        }
        if is_dir {
            if ignored_only && entry.contains_untracked {
                continue;
            }
            if !include_ignored && !ignored_only && entry.contains_ignored {
                continue;
            }
        }
        if !entry.untracked
            && !entry.ignored
            && !entry.empty
            && !(entry.contains_ignored
                && (include_ignored || (ignored_only && !entry.contains_untracked)))
        {
            continue;
        }
        if ignored_only && !entry.ignored && !(is_dir && entry.contains_ignored) {
            continue;
        }
        if !include_ignored && !ignored_only && entry.ignored {
            continue;
        }
        removals.insert((path, is_dir));
    }
    let removal_directories = removals
        .iter()
        .filter(|(_, is_dir)| *is_dir)
        .map(|(path, _)| path.clone())
        .collect::<Vec<_>>();
    removals.retain(|(path, _)| {
        !removal_directories.iter().any(|directory| {
            path != directory
                && path.starts_with(directory)
                && path.get(directory.len()) == Some(&b'/')
        })
    });
    for (path, is_dir) in removals {
        let absolute = worktree_path(root, &path);
        if fs::symlink_metadata(&absolute).is_err() {
            continue;
        }
        if !quiet {
            println!(
                "{} {}{}",
                if dry { "Would remove" } else { "Removing" },
                display_path(&path),
                if is_dir { "/" } else { "" }
            );
        }
        if !dry {
            let result = if is_dir {
                // An unreadable directory cannot be listed, but rmdir still
                // removes it when it is empty.
                fs::remove_dir_all(&absolute).or_else(|_| fs::remove_dir(&absolute))
            } else {
                fs::remove_file(&absolute)
            };
            if let Err(error) = result
                && error.kind() != io::ErrorKind::NotFound
            {
                return Err(error.into());
            }
        }
    }
    Ok(())
}

pub fn rm(parsed: super::options::ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{RM_USAGE}\n")));
    }
    let force = parsed.is_set("force");
    let cached = parsed.is_set("cached");
    let quiet = parsed.is_set("quiet");
    let dry = parsed.is_set("dry-run");
    let ignore_unmatch = parsed.is_set("ignore-unmatch");
    let recursive = parsed.is_set("r");
    let paths = parsed.arguments;
    if paths.is_empty() {
        return Err(usage(
            "No pathspec was given. Which files should I remove?",
            RM_USAGE,
        ));
    }
    let repo = Repository::discover()?;
    let root = require_worktree(&repo)?.to_path_buf();
    let mut index = repo.read_index()?;
    let selected = select_pathspec(&repo, &paths, false)?;
    let matched = index
        .entries
        .iter()
        .filter(|e| selected.matches(&e.path))
        .map(|e| e.path.clone())
        .collect::<Vec<_>>();
    if matched.is_empty() && !ignore_unmatch {
        return Err(Error::Exit(
            1,
            "fatal: pathspec did not match any files\n".into(),
        ));
    }
    for path in matched {
        if !force && !rm_entry_is_safe(&repo, &index, &root, &path, cached)? {
            return Err(Error::fatal(format!(
                "{} has local modifications or staged changes",
                display_path(&path)
            )));
        }
        if !dry {
            let is_gitlink = index
                .find(&path, 0)
                .is_some_and(|entry| entry.mode & 0o170000 == 0o160000);
            index.entries.retain(|e| e.path != path);
            if !cached {
                let p = worktree_path(&root, &path);
                if p.is_file() || fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink())
                {
                    fs::remove_file(p)?;
                } else if p.is_dir() && is_gitlink {
                    fs::remove_dir_all(p)?;
                } else if p.is_dir() && !recursive {
                    return Err(Error::fatal(format!(
                        "not removing '{}' recursively without -r",
                        display_path(&path)
                    )));
                }
            }
        }
        if !quiet {
            println!("rm '{}'", display_path(&path));
        }
    }
    if !dry {
        repo.write_index(&index)?;
    }
    Ok(())
}

pub fn mv(parsed: super::options::ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{MV_USAGE}\n")));
    }
    let force = parsed.is_set("force");
    let dry = parsed.is_set("dry-run");
    let quiet = parsed.is_set("quiet");
    let verbose = parsed.is_set("verbose");
    let keep_going = parsed.is_set("k");
    let paths = parsed.arguments;
    if paths.len() < 2 {
        return Err(usage("usage: git mv <source> <destination>", MV_USAGE));
    }
    let repo = Repository::discover()?;
    let root = require_worktree(&repo)?.to_path_buf();
    let cwd = env::current_dir()?;
    let source_args = &paths[..paths.len() - 1];
    let destination_arg = paths.last().unwrap();
    let destination_has_slash = os_bytes(destination_arg.as_os_str()).ends_with(b"/");
    let destination = mv_argument_path(&root, &cwd, destination_arg.as_os_str())?;
    let destination_abs = worktree_path(&root, &destination);
    let source_paths = source_args
        .iter()
        .map(|source| mv_argument_path(&root, &cwd, source.as_os_str()))
        .collect::<Result<Vec<_>>>()?;
    let destination_exists_directory = destination_abs.is_dir();
    let destination_is_directory =
        source_paths.len() > 1 || destination_has_slash || destination_exists_directory;
    if source_paths.len() > 1 && !destination_abs.is_dir() {
        return Err(Error::fatal("destination must be a directory"));
    }
    if destination_has_slash && !destination_abs.exists() {
        let first = &source_paths[0];
        if !worktree_path(&root, first).is_dir() {
            return Err(Error::fatal("destination directory does not exist"));
        }
    }
    for (at, source) in source_paths.iter().enumerate() {
        for other in &source_paths[at + 1..] {
            let source_prefix = [source.as_slice(), b"/"].concat();
            let other_prefix = [other.as_slice(), b"/"].concat();
            if source.starts_with(&other_prefix) || other.starts_with(&source_prefix) {
                let (child, parent) = if source.len() > other.len() {
                    (source, other)
                } else {
                    (other, source)
                };
                return Err(Error::fatal(format!(
                    "cannot move both '{}' and its parent directory '{}'",
                    display_path(child),
                    display_path(parent)
                )));
            }
        }
    }
    let mut index = repo.read_index()?;
    let mut moved_any = false;
    for source in source_paths {
        if source.is_empty()
            || source == destination
            || destination.starts_with(&[source.as_slice(), b"/"].concat())
        {
            let message = format!("cannot move {} into itself", display_path(&source));
            if !keep_going {
                return Err(Error::fatal(message));
            }
            continue;
        }
        let source_abs = worktree_path(&root, &source);
        if !source_abs.exists() && fs::symlink_metadata(&source_abs).is_err() {
            let message = format!(
                "bad source, source={} is not in the index",
                display_path(&source)
            );
            if !keep_going {
                return Err(Error::fatal(message));
            }
            continue;
        }
        let source_is_directory = source_abs.is_dir();
        let target = if source_args.len() > 1 || destination_exists_directory {
            let name = source_abs
                .file_name()
                .ok_or_else(|| Error::fatal("bad source"))?;
            let mut target = destination.clone();
            if !target.is_empty() {
                target.extend_from_slice(b"/");
            }
            target.extend_from_slice(os_bytes(name));
            target
        } else if destination_has_slash && !destination_abs.exists() && source_is_directory {
            destination.clone()
        } else if destination_is_directory {
            let name = source_abs
                .file_name()
                .ok_or_else(|| Error::fatal("bad source"))?;
            let mut target = destination.clone();
            target.extend_from_slice(b"/");
            target.extend_from_slice(os_bytes(name));
            target
        } else {
            destination.clone()
        };
        let target_abs = worktree_path(&root, &target);
        if let Some(message) =
            validate_mv_destination(&root, &target_abs, destination_is_directory, &target, force)
        {
            if !keep_going {
                return Err(Error::fatal(message));
            }
            continue;
        }
        if index
            .entries
            .iter()
            .any(|entry| entry.path == source && entry.stage() > 0)
        {
            let message = format!(
                "{} is conflicted and cannot be moved",
                display_path(&source)
            );
            if !keep_going {
                return Err(Error::fatal(message));
            }
            continue;
        }
        let prefix = [source.as_slice(), b"/"].concat();
        let mut moved = index
            .entries
            .iter()
            .filter(|entry| entry.path == source || entry.path.starts_with(&prefix))
            .cloned()
            .collect::<Vec<_>>();
        if moved.is_empty() {
            let message = format!("{} is not under version control", display_path(&source));
            if !keep_going {
                return Err(Error::fatal(message));
            }
            continue;
        }
        if !dry {
            if (target_abs.exists() || fs::symlink_metadata(&target_abs).is_ok()) && force {
                if target_abs.is_dir() {
                    fs::remove_dir_all(&target_abs)?;
                } else {
                    fs::remove_file(&target_abs)?;
                }
                index.entries.retain(|entry| {
                    entry.path != target
                        && !entry.path.starts_with(&[target.as_slice(), b"/"].concat())
                });
            }
            if let Some(parent) = target_abs.parent()
                && !parent.is_dir()
            {
                let message = if parent.exists() {
                    "destination is not a directory"
                } else {
                    "destination directory does not exist"
                };
                if !keep_going {
                    return Err(Error::fatal(message));
                }
                continue;
            }
            if force {
                for entry in &mut moved {
                    let absolute = worktree_path(&root, &entry.path);
                    if let Ok((data, mode, metadata)) = read_worktree_file(&absolute, true, true) {
                        let data = repo.convert_worktree_content(
                            &entry.path,
                            &data,
                            WorktreeConversion::Clean,
                        )?;
                        entry.oid = repo.write_object(&GitObject {
                            kind: ObjectKind::Blob,
                            data,
                        })?;
                        entry.mode = mode;
                        apply_stat(entry, &metadata);
                    }
                }
            }
            fs::rename(&source_abs, &target_abs)?;
            index
                .entries
                .retain(|entry| entry.path != source && !entry.path.starts_with(&prefix));
            for mut entry in moved {
                entry.path.splice(0..source.len(), target.iter().copied());
                index.insert(entry)?;
            }
            moved_any = true;
        }
        if verbose && !quiet {
            println!(
                "Renaming {} to {}",
                display_path(&source),
                display_path(&target)
            );
        }
    }
    if !dry && moved_any {
        repo.write_index(&index)?;
    }
    Ok(())
}

fn mv_argument_path(root: &Path, cwd: &Path, argument: &OsStr) -> Result<Vec<u8>> {
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let cwd = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let input = PathBuf::from(argument);
    let full = if input.is_absolute() {
        input
    } else {
        cwd.join(input)
    };
    let relative = full
        .strip_prefix(&root)
        .map_err(|_| Error::fatal("absolute path is outside the repository"))?;
    let mut normalized = PathBuf::new();
    for component in relative.components() {
        match component {
            std::path::Component::CurDir => (),
            std::path::Component::ParentDir => {
                if !normalized.pop() {
                    return Err(Error::fatal("path is outside the repository"));
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    Ok(path_bytes(&normalized))
}

fn validate_mv_destination(
    root: &Path,
    target: &Path,
    destination_is_directory: bool,
    display: &[u8],
    force: bool,
) -> Option<String> {
    if (target.exists() || fs::symlink_metadata(target).is_ok()) && !force {
        if fs::symlink_metadata(target).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return Some("destination exists".to_owned());
        }
        return Some(format!(
            "destination '{}' already exists",
            display_path(display)
        ));
    }
    let mut missing_parent = false;
    let mut parent = target.parent()?;
    while parent.starts_with(root) && parent != root {
        match fs::symlink_metadata(parent) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Some("destination is beyond a symbolic link".to_owned());
            }
            Ok(metadata) if !metadata.is_dir() => {
                return Some("destination is not a directory".to_owned());
            }
            Err(_) => missing_parent = true,
            _ => (),
        }
        parent = parent.parent()?;
    }
    if missing_parent || (destination_is_directory && !target.parent().is_some_and(Path::is_dir)) {
        return Some("destination directory does not exist".to_owned());
    }
    None
}

struct Selection {
    pathspec: Option<Pathspec>,
}
impl Selection {
    fn matches(&self, path: &[u8]) -> bool {
        self.pathspec
            .as_ref()
            .is_none_or(|p| p.match_path(path, None).is_some())
    }
}
fn select_pathspec(repo: &Repository, paths: &[OsString], implicit_all: bool) -> Result<Selection> {
    let root = repo.worktree.as_deref().unwrap_or(Path::new("."));
    let cwd = env::current_dir()?;
    let prefix = cwd.strip_prefix(root).unwrap_or(Path::new(""));
    let prefix = path_bytes(prefix);
    let items = if paths.is_empty() {
        if implicit_all {
            vec![b".".to_vec()]
        } else {
            return Ok(Selection { pathspec: None });
        }
    } else {
        paths
            .iter()
            .map(|p| {
                let path = Path::new(p);
                if path.is_absolute() {
                    path.strip_prefix(root)
                        .map(path_bytes)
                        .unwrap_or_else(|_| os_bytes(p.as_os_str()).to_vec())
                } else {
                    normalize_arg(p.as_os_str())
                }
            })
            .collect()
    };
    let pathspec = Pathspec::parse(
        &items,
        &prefix,
        root.to_string_lossy().as_bytes(),
        GlobalPathspecFlags::from_environment(),
    )?;
    Ok(Selection {
        pathspec: Some(pathspec),
    })
}
fn normalize_arg(arg: &OsStr) -> Vec<u8> {
    let bytes = os_bytes(arg);
    let mut out = bytes.to_vec();
    while out.starts_with(b"./") {
        out.drain(..2);
    }
    while out.ends_with(b"/") {
        out.pop();
    }
    out
}
fn path_bytes(path: &Path) -> Vec<u8> {
    if path == Path::new("") {
        return Vec::new();
    }
    path.to_string_lossy().replace('\\', "/").into_bytes()
}
pub(super) fn warn_unreadable_directory(path: &[u8], error: &io::Error) {
    let reason = error.to_string();
    let reason = reason.split(" (os error").next().unwrap_or(&reason);
    eprintln!(
        "warning: could not open directory '{}/': {reason}",
        String::from_utf8_lossy(path)
    );
}

#[derive(Clone)]
struct FsProvider {
    root: PathBuf,
}
impl IgnoreFileProvider for FsProvider {
    fn read_ignore_file(&self, path: &[u8]) -> Option<Vec<u8>> {
        let path = path_from_bytes(path);
        fs::read(if path.is_absolute() {
            path
        } else {
            self.root.join(path)
        })
        .ok()
    }
}
impl AttributeFileProvider for FsProvider {
    fn read_attribute_file(&self, path: &[u8]) -> Option<Vec<u8>> {
        let path = path_from_bytes(path);
        fs::read(if path.is_absolute() {
            path
        } else {
            self.root.join(path)
        })
        .ok()
    }
}
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    os_string(bytes).into()
}
fn ignore_options(repo: &Repository) -> Result<IgnoreOptions> {
    let config = Config::read_all(Some(repo))?;
    let core_excludes_file = config
        .value("core.excludesFile")
        .map(|v| expand_home(v).into_os_string())
        .map(|p| os_bytes(&p).to_vec());
    Ok(IgnoreOptions {
        git_dir: path_bytes(&repo.git_dir),
        core_excludes_file,
        command_line_patterns: Vec::new(),
    })
}
fn attribute_options(repo: &Repository) -> Result<AttributeOptions> {
    let config = Config::read_all(Some(repo))?;
    let global_attributes_file = config
        .value("core.attributesFile")
        .map(|v| expand_home(v).into_os_string())
        .map(|p| os_bytes(&p).to_vec());
    Ok(AttributeOptions {
        git_dir: path_bytes(&repo.git_dir),
        global_attributes_file,
    })
}
fn expand_home(value: &str) -> PathBuf {
    if let Some(home) = env::var_os("HOME") {
        if value == "~" {
            return home.into();
        }
        if let Some(rest) = value.strip_prefix("~/") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(value)
}
fn config_bool(repo: &Repository, name: &str, default: bool) -> Result<bool> {
    Ok(Config::read_all(Some(repo))?
        .value(name)
        .map(is_true)
        .unwrap_or(default))
}
fn refresh_index(
    repo: &Repository,
    root: &Path,
    index: &mut Index,
    paths: &[OsString],
    ignore_missing: bool,
    really: bool,
) -> Result<()> {
    let selected = select_pathspec(repo, paths, false)?;
    let mut needs = Vec::new();
    for entry in &mut index.entries {
        if !selected.matches(&entry.path) || (!really && entry.flags.assume_valid) {
            continue;
        }
        let path = worktree_path(root, &entry.path);
        if fs::symlink_metadata(&path).is_err() {
            if ignore_missing {
                continue;
            }
            needs.push(entry.path.clone());
            continue;
        }
        if entry_matches_worktree_with_conversion(repo, entry, &path, &entry.path, true, true)? {
            let metadata = fs::symlink_metadata(path)?;
            apply_stat(entry, &metadata);
        } else {
            needs.push(entry.path.clone());
        }
    }
    if !needs.is_empty() {
        return Err(Error::Exit(
            1,
            needs
                .iter()
                .map(|p| format!("{}: needs update\n", display_path(p)))
                .collect(),
        ));
    }
    Ok(())
}
fn gitlink_index_entry(path: &[u8], oid: ObjectId, metadata: &fs::Metadata) -> IndexEntry {
    let mut entry = IndexEntry {
        ctime_seconds: 0,
        ctime_nanoseconds: 0,
        mtime_seconds: 0,
        mtime_nanoseconds: 0,
        dev: 0,
        ino: 0,
        mode: 0o160000,
        uid: 0,
        gid: 0,
        size: 0,
        oid,
        flags: EntryFlags::default(),
        path: path.to_vec(),
    };
    apply_stat(&mut entry, metadata);
    entry
}

fn insert_cacheinfo(
    repo: &Repository,
    index: &mut Index,
    mode: &str,
    oid: &str,
    path: &str,
    add: bool,
) -> Result<()> {
    let mode = u32::from_str_radix(mode, 8).map_err(|_| usage("invalid mode", UPDATE_USAGE))?;
    let oid = ObjectId::from_hex(repo.hash, oid)?;
    if oid.is_null() {
        return Err(Error::fatal("cacheinfo cannot add a null object id"));
    }
    if !matches!(mode & 0o170000, 0o100000 | 0o120000 | 0o160000) {
        return Err(Error::fatal("cacheinfo mode is invalid"));
    }
    let path = path.as_bytes().to_vec();
    if !add && index.find(&path, 0).is_none() {
        return Err(Error::fatal(format!("'{path:?}' is not in the index")));
    }
    index.remove(&path, 0);
    index.insert(IndexEntry {
        ctime_seconds: 0,
        ctime_nanoseconds: 0,
        mtime_seconds: 0,
        mtime_nanoseconds: 0,
        dev: 0,
        ino: 0,
        mode,
        uid: 0,
        gid: 0,
        size: 0,
        oid,
        flags: EntryFlags::default(),
        path,
    })?;
    Ok(())
}
fn parse_index_info(repo: &Repository, index: &mut Index, data: &[u8], nul: bool) -> Result<()> {
    for record in split_records(data, nul) {
        let Some(tab) = record.iter().position(|b| *b == b'\t') else {
            continue;
        };
        let header = &record[..tab];
        let path = record[tab + 1..].to_vec();
        let fields = header
            .split(|b| b.is_ascii_whitespace())
            .filter(|f| !f.is_empty())
            .collect::<Vec<_>>();
        if fields.len() < 2 {
            return Err(Error::fatal("malformed index info"));
        }
        let mode_text = std::str::from_utf8(fields[0]).map_err(|_| Error::fatal("invalid mode"))?;
        let mode = u32::from_str_radix(mode_text, 8).map_err(|_| Error::fatal("invalid mode"))?;
        if mode == 0 {
            index.entries.retain(|e| e.path != path);
            continue;
        }
        let (oid_text, stage) = if fields.len() >= 3
            && matches!(fields[1], b"blob" | b"tree" | b"commit")
        {
            (
                std::str::from_utf8(fields[2]).map_err(|_| Error::fatal("invalid object name"))?,
                0,
            )
        } else {
            let stage = if fields.len() >= 3 {
                std::str::from_utf8(fields[2])
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0)
            } else {
                0
            };
            (
                std::str::from_utf8(fields[1]).map_err(|_| Error::fatal("invalid object name"))?,
                stage,
            )
        };
        let oid = ObjectId::from_hex(repo.hash, oid_text)?;
        index
            .entries
            .retain(|e| e.path != path || e.stage() == 0 && stage == 0);
        index.insert(IndexEntry {
            ctime_seconds: 0,
            ctime_nanoseconds: 0,
            mtime_seconds: 0,
            mtime_nanoseconds: 0,
            dev: 0,
            ino: 0,
            mode,
            uid: 0,
            gid: 0,
            size: 0,
            oid,
            flags: EntryFlags {
                stage,
                ..EntryFlags::default()
            },
            path,
        })?;
    }
    Ok(())
}
fn parse_chmod(value: &str) -> Result<bool> {
    match value {
        "+x" => Ok(true),
        "-x" => Ok(false),
        _ => Err(usage("--chmod must be +x or -x", ADD_USAGE)),
    }
}
fn parse_version(value: &str) -> Result<u32> {
    let v = value
        .parse::<u32>()
        .map_err(|_| usage("invalid index version", UPDATE_USAGE))?;
    if (2..=4).contains(&v) {
        Ok(v)
    } else {
        Err(usage("index version must be 2, 3, or 4", UPDATE_USAGE))
    }
}
fn usage(message: &str, usage: &str) -> Error {
    Error::Usage(format!("error: {message}\n{usage}"))
}
fn split_records(data: &[u8], nul: bool) -> Vec<Vec<u8>> {
    let delim = if nul { 0 } else { b'\n' };
    data.split(|b| *b == delim)
        .filter(|v| !v.is_empty())
        .map(|v| v.strip_suffix(b"\r").unwrap_or(v).to_vec())
        .collect()
}
#[cfg(unix)]
fn os_string(bytes: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStringExt;
    OsString::from_vec(bytes.to_vec())
}
#[cfg(not(unix))]
fn os_string(bytes: &[u8]) -> OsString {
    OsString::from(String::from_utf8_lossy(bytes).into_owned())
}
fn display_path(path: &[u8]) -> String {
    String::from_utf8_lossy(path).into_owned()
}
pub(super) fn display_path_bytes(path: &[u8], quote: bool) -> Vec<u8> {
    if !quote
        || path
            .iter()
            .all(|b| (0x20..0x7f).contains(b) && *b != b'"' && *b != b'\\')
    {
        return path.to_vec();
    }
    let mut out = vec![b'"'];
    for b in path {
        match *b {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b if !(0x20..0x7f).contains(&b) => {
                out.extend_from_slice(format!("\\{:03o}", b).as_bytes())
            }
            b => out.push(b),
        }
    }
    out.push(b'"');
    out
}
fn abbreviate(oid: &str, min: Option<usize>) -> String {
    let n = min.unwrap_or(oid.len());
    oid[..n.min(oid.len())].to_owned()
}
fn push_sep(out: &mut Vec<u8>, nul: bool) {
    out.push(if nul { 0 } else { b'\n' });
}
fn interpolate_format(format: &[u8], out: &mut Vec<u8>, mut field: impl FnMut(&str) -> Vec<u8>) {
    let mut at = 0;
    while at < format.len() {
        if format[at] == b'%' && format.get(at + 1) == Some(&b'%') {
            out.push(b'%');
            at += 2;
        } else if format[at..].starts_with(b"%x") && at + 3 < format.len() {
            if let Ok(hex) = std::str::from_utf8(&format[at + 2..at + 4])
                && let Ok(value) = u8::from_str_radix(hex, 16)
            {
                out.push(value);
                at += 4;
            } else {
                out.push(format[at]);
                at += 1;
            }
        } else if format[at..].starts_with(b"%(")
            && let Some(end) = format[at + 2..].iter().position(|b| *b == b')')
        {
            if let Ok(name) = std::str::from_utf8(&format[at + 2..at + 2 + end]) {
                out.extend_from_slice(&field(name));
            }
            at += end + 3;
        } else {
            out.push(format[at]);
            at += 1;
        }
    }
}

fn rm_entry_is_safe(
    repo: &Repository,
    index: &Index,
    root: &Path,
    path: &[u8],
    cached: bool,
) -> Result<bool> {
    let Some(entry) = index.find(path, 0) else {
        let conflict_entries = index
            .entries
            .iter()
            .filter(|candidate| candidate.path == path && candidate.stage() != 0)
            .collect::<Vec<_>>();
        if cached || conflict_entries.is_empty() {
            return Ok(false);
        }
        let worktree_path = worktree_path(root, path);
        if matches!(
            fs::symlink_metadata(&worktree_path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        ) {
            return Ok(true);
        }
        for conflict_entry in conflict_entries {
            if entry_matches_worktree_with_conversion(
                repo,
                conflict_entry,
                &worktree_path,
                &conflict_entry.path,
                true,
                true,
            )? {
                return Ok(true);
            }
        }
        return Ok(false);
    };
    let matches_worktree = entry_matches_worktree_with_conversion(
        repo,
        entry,
        &worktree_path(root, path),
        path,
        true,
        true,
    )?;
    let head_matches = repo
        .read_tree_entries("HEAD")
        .ok()
        .and_then(|entries| entries.into_iter().find(|candidate| candidate.path == path))
        .is_some_and(|head| head.oid == entry.oid && head.mode == entry.mode);
    Ok(if cached {
        head_matches || matches_worktree
    } else {
        head_matches && matches_worktree
    })
}

fn inherit_stat(old: &[IndexEntry], new: &mut [IndexEntry]) {
    for entry in new {
        if let Some(found) = old
            .iter()
            .find(|old| old.path == entry.path && old.oid == entry.oid && old.mode == entry.mode)
        {
            entry.ctime_seconds = found.ctime_seconds;
            entry.ctime_nanoseconds = found.ctime_nanoseconds;
            entry.mtime_seconds = found.mtime_seconds;
            entry.mtime_nanoseconds = found.mtime_nanoseconds;
            entry.dev = found.dev;
            entry.ino = found.ino;
            entry.uid = found.uid;
            entry.gid = found.gid;
            entry.size = found.size;
        }
    }
}
fn merge_two_tree(
    repo: &Repository,
    index: &[IndexEntry],
    head: &[IndexEntry],
    target: &[IndexEntry],
    reset: bool,
    ignore_worktree: bool,
    root: &Path,
) -> Result<Vec<IndexEntry>> {
    let paths = index
        .iter()
        .chain(head)
        .chain(target)
        .map(|e| e.path.clone())
        .collect::<BTreeSet<_>>();
    let mut result = Vec::new();
    for path in paths {
        let current = index.iter().find(|e| e.path == path && e.stage() == 0);
        let old = head.iter().find(|e| e.path == path);
        let new = target.iter().find(|e| e.path == path);
        let same = |a: Option<&IndexEntry>, b: Option<&IndexEntry>| match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => a.oid == b.oid && a.mode == b.mode,
            _ => false,
        };
        let clean = current.is_none_or(|entry| {
            ignore_worktree
                || entry_matches_worktree_with_conversion(
                    repo,
                    entry,
                    &worktree_path(root, &path),
                    &path,
                    true,
                    true,
                )
                .unwrap_or(false)
        });
        let chosen = if reset || same(current, old) {
            new
        } else if same(current, new) || same(old, new) {
            current
        } else if (current.is_none() && old.is_none()) || (clean && current.is_some()) {
            new
        } else {
            return Err(Error::fatal(format!(
                "local changes would be overwritten by merge: {}",
                display_path(&path)
            )));
        };
        if let Some(entry) = chosen {
            result.push(entry.clone());
        }
    }
    Ok(result)
}
fn merge_three_tree(
    base: &[IndexEntry],
    ours: &[IndexEntry],
    theirs: &[IndexEntry],
) -> Vec<IndexEntry> {
    let paths = base
        .iter()
        .chain(ours)
        .chain(theirs)
        .map(|e| e.path.clone())
        .collect::<BTreeSet<_>>();
    let mut result = Vec::new();
    for path in paths {
        let b = base.iter().find(|e| e.path == path);
        let o = ours.iter().find(|e| e.path == path);
        let t = theirs.iter().find(|e| e.path == path);
        let same = |a: Option<&IndexEntry>, b: Option<&IndexEntry>| match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => a.oid == b.oid && a.mode == b.mode,
            _ => false,
        };
        if let (Some(base), None, None) = (b, o, t) {
            let mut entry = base.clone();
            entry.flags.stage = 1;
            result.push(entry);
        } else if same(o, t) {
            if let Some(entry) = o {
                result.push(entry.clone());
            }
        } else if same(b, o) {
            if let Some(entry) = t {
                result.push(entry.clone());
            }
        } else if same(b, t) {
            if let Some(entry) = o {
                result.push(entry.clone());
            }
        } else {
            for (stage, entry) in [(1, b), (2, o), (3, t)] {
                if let Some(entry) = entry {
                    let mut entry = entry.clone();
                    entry.flags.stage = stage;
                    result.push(entry);
                }
            }
        }
    }
    result.sort_by(|a, b| a.path.cmp(&b.path).then(a.stage().cmp(&b.stage())));
    result
}
