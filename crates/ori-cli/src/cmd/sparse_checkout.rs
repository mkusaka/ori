use std::collections::BTreeSet;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};

use ori_core::config::{Config, is_true, write_lockfile};
use ori_core::fsync::{self, Component as FsyncComponent, Policy as FsyncPolicy};
use ori_core::index::{EntryFlags, Index, IndexEntry, IndexExtension};
use ori_core::repo::Repository;
use ori_core::walk::{EntryKind, WalkOptions, walk_worktree};
use ori_core::wildmatch::{WM_PATHNAME, wildmatch};
use ori_core::worktree::{
    WorktreeConversion, apply_stat, checkout_blob, entry_matches_worktree, os_bytes,
    require_worktree, worktree_path,
};
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git sparse-checkout (init | list | set | add | reapply | disable | check-rules | clean) [<options>]\n";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(None, "cone", true, "use cone mode"),
    Opt::boolean(None, "sparse-index", true, "use a sparse index"),
    Opt::boolean(None, "stdin", false, "read paths from standard input"),
    Opt::boolean(None, "skip-checks", false, "skip directory validation"),
    Opt::string(None, "rules-file", "file", false, "read rules from a file"),
    Opt::boolean(Some('z'), "null", false, "use NUL-delimited paths"),
    Opt::boolean(Some('f'), "force", false, "force operation"),
    Opt::boolean(Some('n'), "dry-run", false, "show what would be removed"),
    Opt::boolean(Some('v'), "verbose", false, "show detailed output"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        print!("{USAGE}");
        return Ok(());
    }
    let Some(command) = parsed.arguments.first().and_then(|arg| arg.to_str()) else {
        return Err(Error::Usage(format!("{USAGE}\n")));
    };
    let args = &parsed.arguments[1..];
    let repo = Repository::discover()?;
    if command == "check-rules" {
        return check_rules(&repo, &parsed);
    }
    let root = require_worktree(&repo)?.to_path_buf();
    match command {
        "init" => initialize(&repo, &root, &parsed),
        "set" => update(&repo, &root, &parsed, args, false),
        "add" => update(&repo, &root, &parsed, args, true),
        "list" => list(&repo, &parsed),
        "disable" => disable(&repo, &root),
        "reapply" => reapply(&repo, &root, &parsed),
        "clean" => clean(&repo, &root, &parsed),
        other => Err(Error::Usage(format!(
            "error: unknown subcommand: `{other}'\n{USAGE}"
        ))),
    }
}

fn initialize(repo: &Repository, root: &Path, parsed: &ParsedArgs) -> Result<()> {
    let sparse = sparse_path(repo);
    if !sparse.exists() {
        write_rules(repo, &sparse, b"/*\n!/*/\n")?;
    }
    enable_config(
        repo,
        parsed.boolean("cone").unwrap_or(true),
        parsed.boolean("sparse-index").unwrap_or(false),
    )?;
    apply(
        repo,
        root,
        &sparse,
        parsed.boolean("cone").unwrap_or(true),
        parsed.boolean("sparse-index").unwrap_or(false),
    )
}

fn update(
    repo: &Repository,
    root: &Path,
    parsed: &ParsedArgs,
    args: &[std::ffi::OsString],
    add: bool,
) -> Result<()> {
    let config = Config::read_all(Some(repo))?;
    let cone = parsed
        .boolean("cone")
        .unwrap_or_else(|| config.value("core.sparseCheckoutCone").is_none_or(is_true));
    let sparse_index = parsed
        .boolean("sparse-index")
        .unwrap_or_else(|| config.value("index.sparse").is_some_and(is_true));
    let sparse = sparse_path(repo);
    let mut paths = args
        .iter()
        .map(|arg| os_bytes(arg).to_vec())
        .collect::<Vec<_>>();
    if parsed.is_set("stdin") {
        let mut data = Vec::new();
        io::stdin().read_to_end(&mut data)?;
        paths = split_records(&data, false);
    }
    let mut values = if add && sparse.exists() {
        fs::read(&sparse)?
    } else {
        Vec::new()
    };
    if !add && !cone {
        let cwd = env::current_dir()?;
        if cwd != root {
            return Err(Error::fatal(
                "run from the toplevel directory in non-cone mode",
            ));
        }
    }
    if cone {
        let cwd = env::current_dir()?;
        let prefix = cwd.strip_prefix(root).unwrap_or(Path::new(""));
        let prefix = os_bytes(prefix.as_os_str());
        let mut dirs = if add {
            cone_dirs(&values)
        } else {
            BTreeSet::new()
        };
        for path in paths {
            let path = normalize_path(&path, prefix);
            if path.is_empty() {
                continue;
            }
            let absolute = worktree_path(root, &path);
            if !parsed.is_set("skip-checks") && absolute.exists() && !absolute.is_dir() {
                return Err(Error::fatal(format!(
                    "{} is not a directory",
                    String::from_utf8_lossy(&path)
                )));
            }
            dirs.insert(path);
        }
        values = encode_cone(&dirs);
    } else {
        for path in paths {
            values.extend_from_slice(&path);
            values.push(b'\n');
        }
    }
    let path = sparse_path(repo);
    write_rules(repo, &path, &values)?;
    enable_config(repo, cone, sparse_index)?;
    apply(repo, root, &path, cone, sparse_index)
}

fn list(repo: &Repository, _parsed: &ParsedArgs) -> Result<()> {
    let config = Config::read_all(Some(repo))?;
    if !config.value("core.sparseCheckout").is_some_and(is_true) {
        return Err(Error::fatal("this worktree is not sparse"));
    }
    let path = sparse_path(repo);
    if !path.exists() {
        return Err(Error::fatal(
            "this worktree is not sparse (sparse-checkout file may not exist)",
        ));
    }
    let bytes = fs::read(path)?;
    let cone = config.value("core.sparseCheckoutCone").is_none_or(is_true);
    if cone {
        let dirs = cone_dirs(&bytes);
        if !dirs.is_empty() {
            for dir in dirs {
                println!("{}", String::from_utf8_lossy(&dir));
            }
            return Ok(());
        }
        if bytes == b"/*\n!/*/\n" {
            return Ok(());
        }
    }
    io::stdout().write_all(&bytes)?;
    Ok(())
}

fn disable(repo: &Repository, root: &Path) -> Result<()> {
    apply_with_rules(repo, root, b"/*\n", false, false)?;
    clear_config(repo, "core.sparseCheckout")?;
    clear_config(repo, "core.sparseCheckoutCone")?;
    clear_config(repo, "index.sparse")?;
    Ok(())
}

fn reapply(repo: &Repository, root: &Path, parsed: &ParsedArgs) -> Result<()> {
    let config = Config::read_all(Some(repo))?;
    let cone = parsed
        .boolean("cone")
        .unwrap_or_else(|| config.value("core.sparseCheckoutCone").is_none_or(is_true));
    let sparse_index = parsed
        .boolean("sparse-index")
        .unwrap_or_else(|| config.value("index.sparse").is_some_and(is_true));
    let path = sparse_path(repo);
    enable_config(repo, cone, sparse_index)?;
    apply(repo, root, &path, cone, sparse_index)
}

fn clean(repo: &Repository, root: &Path, parsed: &ParsedArgs) -> Result<()> {
    let config = Config::read_all(Some(repo))?;
    if !config.value("core.sparseCheckout").is_some_and(is_true) {
        return Err(Error::fatal("this worktree is not sparse"));
    }
    if !parsed.is_set("force")
        && !parsed.is_set("dry-run")
        && config.value("clean.requireForce").is_none_or(is_true)
    {
        return Err(Error::fatal(
            "refusing to clean: clean.requireForce is true",
        ));
    }
    let rules = fs::read(sparse_path(repo)).unwrap_or_default();
    let cone = config.value("core.sparseCheckoutCone").is_none_or(is_true);
    let mut index = repo.read_index()?;
    index.entries = repo.expand_sparse_index_entries(&index)?;
    let tracked = index
        .entries
        .iter()
        .map(|entry| entry.path.clone())
        .collect::<BTreeSet<_>>();
    let paths = walk_worktree(
        root,
        &index.entries,
        None,
        None,
        WalkOptions {
            skip_git_entries: true,
            current_git_dir: Some(&repo.git_dir),
            ..WalkOptions::default()
        },
        super::worktree::warn_unreadable_directory,
    )?;
    let mut directories = paths
        .iter()
        .filter(|entry| entry.kind == EntryKind::Directory)
        .map(|entry| entry.path.clone())
        .collect::<Vec<_>>();
    directories.sort_by(|left, right| left.len().cmp(&right.len()).then(left.cmp(right)));
    let mut selected = Vec::<Vec<u8>>::new();
    for directory in directories {
        if selected
            .iter()
            .any(|parent| directory.starts_with(&[parent.as_slice(), b"/"].concat()))
        {
            continue;
        }
        let prefix = [directory.as_slice(), b"/"].concat();
        let files = paths
            .iter()
            .filter(|entry| entry.kind != EntryKind::Directory && entry.path.starts_with(&prefix))
            .collect::<Vec<_>>();
        if files.is_empty()
            || !tracked.iter().any(|path| path.starts_with(&prefix))
            || files.iter().any(|entry| {
                tracked.contains(&entry.path) || matches_rules(&rules, &entry.path, cone)
            })
            || tracked
                .iter()
                .any(|path| path.starts_with(&prefix) && worktree_path(root, path).exists())
        {
            continue;
        }
        selected.push(directory);
    }
    let verbose = parsed.is_set("verbose");
    let dry_run = parsed.is_set("dry-run");
    let mut output = BTreeSet::new();
    if verbose {
        for directory in &selected {
            let prefix = [directory.as_slice(), b"/"].concat();
            for entry in &paths {
                if entry.kind != EntryKind::Directory
                    && entry.path.starts_with(&prefix)
                    && !tracked.contains(&entry.path)
                    && !matches_rules(&rules, &entry.path, cone)
                {
                    output.insert(entry.path.clone());
                }
            }
        }
    } else {
        output.extend(
            selected
                .iter()
                .map(|directory| [directory.as_slice(), b"/"].concat()),
        );
    }
    for path in output {
        println!(
            "{} {}",
            if dry_run { "Would remove" } else { "Removing" },
            String::from_utf8_lossy(&path)
        );
    }
    if !dry_run {
        for directory in selected {
            let path = worktree_path(root, &directory);
            match fs::remove_dir_all(path) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(())
}

fn check_rules(repo: &Repository, parsed: &ParsedArgs) -> Result<()> {
    let config = Config::read_all(Some(repo))?;
    let cone = parsed
        .boolean("cone")
        .unwrap_or_else(|| config.value("core.sparseCheckoutCone").is_none_or(is_true));
    let rules = if let Some(file) = parsed.value("rules-file") {
        fs::read(PathBuf::from(file))?
    } else {
        fs::read(sparse_path(repo)).unwrap_or_default()
    };
    let mut stdin = io::stdin().lock();
    let delim = if parsed.is_set("null") { 0 } else { b'\n' };
    let mut line = Vec::new();
    loop {
        line.clear();
        if stdin.read_until(delim, &mut line)? == 0 {
            break;
        }
        if line.last() == Some(&delim) {
            line.pop();
        }
        let path = decode_quoted_path(&line);
        if matches_rules(&rules, &path, cone) {
            let mut stdout = io::stdout().lock();
            stdout.write_all(&path)?;
            stdout.write_all(&[delim])?;
            stdout.flush()?;
        }
    }
    Ok(())
}

fn apply(
    repo: &Repository,
    root: &Path,
    sparse: &Path,
    cone: bool,
    sparse_index: bool,
) -> Result<()> {
    let rules = fs::read(sparse).unwrap_or_default();
    apply_with_rules(repo, root, &rules, cone, sparse_index)
}

fn apply_with_rules(
    repo: &Repository,
    root: &Path,
    rules: &[u8],
    cone: bool,
    sparse_index: bool,
) -> Result<()> {
    let mut index = repo.read_index()?;
    index.entries = repo.expand_sparse_index_entries(&index)?;
    let mut dirty = Vec::new();
    let config = Config::read_all(Some(repo))?;
    let file_mode = config.value("core.filemode").is_none_or(is_true);
    let symlinks = config.value("core.symlinks").is_none_or(is_true);
    for entry in &mut index.entries {
        if entry.mode & 0o170000 == 0o040000 {
            continue;
        }
        let included = matches_rules(rules, &entry.path, cone);
        let absolute = worktree_path(root, &entry.path);
        let exists = fs::symlink_metadata(&absolute).is_ok();
        if included {
            entry.flags.skip_worktree = false;
            if !entry.flags.intent_to_add {
                entry.flags.extended = false;
            }
            if !exists && entry.stage() == 0 && entry.mode & 0o170000 != 0o160000 {
                let object = repo.read_object(&entry.oid)?;
                let content = repo.convert_worktree_content(
                    &entry.path,
                    &object.data,
                    WorktreeConversion::Smudge,
                )?;
                checkout_blob(&absolute, entry, &content, symlinks, true)?;
                if let Ok(metadata) = fs::symlink_metadata(&absolute) {
                    apply_stat(entry, &metadata);
                }
            }
        } else {
            entry.flags.extended = true;
            entry.flags.skip_worktree = true;
            if exists && entry.stage() == 0 {
                if entry_matches_worktree(entry, &absolute, file_mode, symlinks)? {
                    if absolute.is_dir() {
                        fs::remove_dir_all(&absolute)?;
                    } else {
                        fs::remove_file(&absolute)?;
                    }
                } else {
                    dirty.push(String::from_utf8_lossy(&entry.path).into_owned());
                }
            }
        }
    }
    if index.entries.iter().any(|entry| entry.flags.extended) {
        index.version = index.version.max(3);
    }
    index.extensions.retain(|ext| ext.signature() != *b"sdir");
    if sparse_index && cone {
        collapse_sparse_directories(repo, &mut index)?;
    }
    repo.write_index(&index)?;
    if !dirty.is_empty() {
        eprintln!(
            "warning: The following paths are not up to date and were left alone:\n{}",
            dirty.join("\n")
        );
    }
    Ok(())
}

fn collapse_sparse_directories(repo: &Repository, index: &mut Index) -> Result<()> {
    let mut candidates = BTreeSet::new();
    for entry in &index.entries {
        for (at, byte) in entry.path.iter().enumerate() {
            if *byte == b'/' {
                candidates.insert(entry.path[..at].to_vec());
            }
        }
    }
    let mut selected = Vec::<Vec<u8>>::new();
    let mut sparse_entries = Vec::new();
    for directory in candidates {
        if selected
            .iter()
            .any(|parent| directory.starts_with(&[parent.as_slice(), b"/"].concat()))
        {
            continue;
        }
        let prefix = [directory.as_slice(), b"/"].concat();
        let children = index
            .entries
            .iter()
            .filter(|entry| entry.path.starts_with(&prefix))
            .collect::<Vec<_>>();
        if children.is_empty()
            || children.iter().any(|entry| {
                !entry.flags.skip_worktree || entry.flags.intent_to_add || entry.stage() != 0
            })
        {
            continue;
        }
        let mut subtree = Index::new(index.version, repo.hash)?;
        subtree.entries = children
            .iter()
            .map(|entry| {
                let mut child = (*entry).clone();
                child.path = child.path[prefix.len()..].to_vec();
                child.flags.skip_worktree = false;
                child.flags.extended = child.flags.intent_to_add;
                child
            })
            .collect();
        let oid = repo.write_tree_from_index(&subtree, false)?;
        let mut path = directory.clone();
        path.push(b'/');
        sparse_entries.push(IndexEntry {
            ctime_seconds: 0,
            ctime_nanoseconds: 0,
            mtime_seconds: 0,
            mtime_nanoseconds: 0,
            dev: 0,
            ino: 0,
            mode: 0o040000,
            uid: 0,
            gid: 0,
            size: 0,
            oid,
            flags: EntryFlags {
                extended: true,
                skip_worktree: true,
                ..EntryFlags::default()
            },
            path,
        });
        selected.push(directory);
    }
    if !sparse_entries.is_empty() {
        index.entries.retain(|entry| {
            !selected.iter().any(|directory| {
                entry
                    .path
                    .starts_with(&[directory.as_slice(), b"/"].concat())
            })
        });
        index.entries.extend(sparse_entries);
        index
            .entries
            .sort_by(|left, right| left.path.cmp(&right.path));
        index
            .extensions
            .push(IndexExtension::SparseDirectory(Vec::new()));
        index.version = index.version.max(3);
    }
    Ok(())
}

fn sparse_path(repo: &Repository) -> PathBuf {
    repo.git_dir.join("info/sparse-checkout")
}
fn write_rules(_repo: &Repository, path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut lock_name = path.as_os_str().to_os_string();
    lock_name.push(".lock");
    let lock = PathBuf::from(lock_name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .map_err(|error| Error::fatal(format!("Unable to create '{}': {error}", lock.display())))?;
    let result = (|| -> Result<()> {
        file.write_all(bytes)?;
        fsync::sync(&file, FsyncComponent::Other, &FsyncPolicy::disabled())?;
        fs::rename(&lock, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(lock);
    }
    result
}

fn enable_config(repo: &Repository, cone: bool, sparse_index: bool) -> Result<()> {
    set_config(repo, "extensions.worktreeConfig", "true")?;
    set_config(repo, "core.sparseCheckout", "true")?;
    set_config(
        repo,
        "core.sparseCheckoutCone",
        if cone { "true" } else { "false" },
    )?;
    set_config(
        repo,
        "index.sparse",
        if sparse_index && cone {
            "true"
        } else {
            "false"
        },
    )
}

fn config_path(repo: &Repository) -> PathBuf {
    if repo.git_dir != repo.common_dir {
        repo.git_dir.join("config.worktree")
    } else if repo.worktree.is_some()
        && Config::read_all(Some(repo))
            .ok()
            .and_then(|config| config.value("extensions.worktreeConfig").map(str::to_owned))
            .is_some_and(|value| is_true(&value))
    {
        repo.common_dir.join("config.worktree")
    } else {
        repo.common_dir.join("config")
    }
}

fn set_config(repo: &Repository, key: &str, value: &str) -> Result<()> {
    let path = if key.eq_ignore_ascii_case("extensions.worktreeConfig")
        || key.eq_ignore_ascii_case("core.repositoryFormatVersion")
    {
        repo.common_dir.join("config")
    } else {
        config_path(repo)
    };
    let old = fs::read_to_string(&path).unwrap_or_default();
    let filtered = remove_config_key(&old, key);
    let (section, name) = key.split_once('.').ok_or("invalid config key")?;
    let contents = format!("{}\n[{section}]\n\t{name} = {value}\n", filtered.trim_end());
    write_lockfile(&path, contents.as_bytes())
}

fn clear_config(repo: &Repository, key: &str) -> Result<()> {
    let path = config_path(repo);
    let old = fs::read_to_string(&path).unwrap_or_default();
    write_lockfile(&path, remove_config_key(&old, key).as_bytes())
}

fn remove_config_key(contents: &str, key: &str) -> String {
    let (wanted_section, wanted_key) = key.split_once('.').unwrap_or(("", key));
    let mut section = String::new();
    contents
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                section = trimmed
                    .trim_start_matches('[')
                    .split([' ', '"', ']'])
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                true
            } else {
                !(section == wanted_section.to_ascii_lowercase()
                    && trimmed
                        .split(['=', ' ', '\t'])
                        .next()
                        .is_some_and(|found| found.eq_ignore_ascii_case(wanted_key)))
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn encode_cone(dirs: &BTreeSet<Vec<u8>>) -> Vec<u8> {
    let mut out = b"/*\n!/*/\n".to_vec();
    let selected = dirs
        .iter()
        .filter(|dir| {
            !dirs.iter().any(|parent| {
                parent != *dir && dir.starts_with(&[parent.as_slice(), b"/"].concat())
            })
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut parents = BTreeSet::new();
    for dir in &selected {
        let parts = dir.split(|b| *b == b'/').collect::<Vec<_>>();
        let mut prefix = Vec::new();
        for component in &parts[..parts.len().saturating_sub(1)] {
            if !prefix.is_empty() {
                prefix.push(b'/');
            }
            prefix.extend_from_slice(component);
            parents.insert(prefix.clone());
        }
    }
    for parent in &parents {
        out.push(b'/');
        out.extend_from_slice(parent);
        out.extend_from_slice(b"/\n!");
        out.push(b'/');
        out.extend_from_slice(parent);
        out.extend_from_slice(b"/*/\n");
    }
    for dir in selected {
        out.push(b'/');
        out.extend_from_slice(&dir);
        out.extend_from_slice(b"/\n");
    }
    out
}

fn cone_dirs(rules: &[u8]) -> BTreeSet<Vec<u8>> {
    let lines = rules.split(|byte| *byte == b'\n').collect::<Vec<_>>();
    lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            if line.starts_with(b"/") && line.ends_with(b"/") && *line != b"/*/" {
                let dir = line[1..line.len() - 1].to_vec();
                let parent_rule = [b"!/".as_slice(), dir.as_slice(), b"/*/"].concat();
                if lines
                    .get(index + 1)
                    .is_some_and(|next| **next == parent_rule)
                {
                    None
                } else {
                    Some(dir)
                }
            } else {
                None
            }
        })
        .collect()
}

fn matches_rules(rules: &[u8], path: &[u8], cone: bool) -> bool {
    if cone {
        if rules == b"/*\\n" {
            return true;
        }
        if !path.contains(&b'/') {
            return true;
        }
        let parent_end = path.iter().rposition(|byte| *byte == b'/').unwrap_or(0);
        let parent_dir = &path[..parent_end];
        return cone_dirs(rules).iter().any(|dir| {
            path.starts_with(&[dir.as_slice(), b"/"].concat())
                || dir.starts_with(&[parent_dir, b"/"].concat())
                || dir == path
        });
    }
    let prefixes = path_prefixes(path);
    let mut included = false;
    for raw in rules.split(|b| *b == b'\n') {
        if raw.is_empty() {
            continue;
        }
        let negative = raw.starts_with(b"!");
        let pattern = if negative { &raw[1..] } else { raw };
        if pattern.starts_with(b"#") {
            continue;
        }
        let pattern = pattern.strip_prefix(b"/").unwrap_or(pattern);
        let pattern = pattern.strip_suffix(b"/").unwrap_or(pattern);
        let has_slash = pattern.contains(&b'/');
        let matches = prefixes.iter().any(|prefix| {
            if has_slash {
                wildmatch(pattern, prefix, WM_PATHNAME)
            } else {
                prefix
                    .rsplit(|byte| *byte == b'/')
                    .next()
                    .is_some_and(|base| wildmatch(pattern, base, WM_PATHNAME))
            }
        });
        if matches {
            included = !negative;
        }
    }
    included
}

fn path_prefixes(path: &[u8]) -> Vec<&[u8]> {
    let mut prefixes = Vec::new();
    for (index, byte) in path.iter().enumerate() {
        if *byte == b'/' {
            prefixes.push(&path[..index]);
        }
    }
    prefixes.push(path);
    prefixes
}

fn normalize_path(path: &[u8], prefix: &[u8]) -> Vec<u8> {
    let mut value = path
        .iter()
        .copied()
        .filter(|b| *b != b'\\')
        .collect::<Vec<_>>();
    while value.starts_with(b"./") {
        value.drain(..2);
    }
    while value.ends_with(b"/") {
        value.pop();
    }
    if !value.starts_with(b"/") && !prefix.is_empty() {
        let mut joined = prefix.to_vec();
        joined.push(b'/');
        joined.extend_from_slice(&value);
        value = joined;
    }
    value
}

fn split_records(data: &[u8], nul: bool) -> Vec<Vec<u8>> {
    let delimiter = if nul { 0 } else { b'\n' };
    data.split(|byte| *byte == delimiter)
        .filter(|line| !line.is_empty())
        .map(decode_quoted_path)
        .collect()
}

fn decode_quoted_path(path: &[u8]) -> Vec<u8> {
    if path.len() < 2 || path[0] != b'"' || *path.last().unwrap_or(&0) != b'"' {
        return path.to_vec();
    }
    let mut out = Vec::new();
    let mut i = 1;
    while i + 1 < path.len() {
        if path[i] == b'\\' && i + 1 < path.len() - 1 {
            i += 1;
            out.push(match path[i] {
                b'n' => b'\n',
                b't' => b'\t',
                b'r' => b'\r',
                other => other,
            });
        } else {
            out.push(path[i]);
        }
        i += 1;
    }
    out
}
