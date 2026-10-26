//! Submodule porcelain built on ori's config, index, object, ref, revision and
//! work-tree engines.  Submodule gitdirs are kept under the superproject's
//! common git directory and linked to their work trees with gitfiles.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use ori_core::config::{Config, write_lockfile};
use ori_core::index::{EntryFlags, Index, IndexEntry};
use ori_core::object::{GitObject, ObjectKind};
use ori_core::repo::{Repository, absolute_path};
use ori_core::worktree::{
    WorktreeConversion, apply_stat, checkout_blob, os_bytes, require_worktree, worktree_path,
};
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs, ParsedToken};

pub(super) const USAGE: &str = "usage: git submodule [--quiet] [<command>] [<options>]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(Some('q'), "quiet", false, "suppress output"),
    Opt::boolean(
        None,
        "cached",
        false,
        "use the index instead of the work tree",
    ),
    Opt::boolean(None, "recursive", false, "recurse into nested submodules"),
    Opt::boolean(Some('f'), "force", false, "force the operation"),
    Opt::boolean(None, "all", false, "operate on all submodules"),
    Opt::boolean(None, "init", false, "initialize missing submodules"),
    Opt::boolean(None, "remote", false, "use the remote-tracking branch"),
    Opt::boolean(None, "no-fetch", false, "do not fetch from the remote"),
    Opt::boolean(None, "checkout", false, "checkout the recorded commit"),
    Opt::boolean(None, "rebase", false, "rebase the current branch"),
    Opt::boolean(None, "merge", false, "merge the recorded commit"),
    Opt::boolean(None, "files", false, "compare the index and work tree"),
    Opt::boolean(None, "for-status", false, "format for status output").hidden(),
    Opt::boolean(None, "default", false, "remove the configured branch"),
    Opt::string(
        Some('b'),
        "branch",
        "branch",
        false,
        "set the tracking branch",
    ),
    Opt::string(None, "name", "name", false, "set the submodule name"),
    Opt::string(None, "depth", "depth", false, "create a shallow clone"),
    Opt::string(Some('j'), "jobs", "n", false, "number of parallel jobs"),
    Opt::string(
        None,
        "reference",
        "repository",
        false,
        "reference repository",
    ),
    Opt::integer(Some('n'), "summary-limit", "n", false, "limit the summary"),
];

#[derive(Clone, Debug)]
struct Submodule {
    name: String,
    path: Vec<u8>,
    url: Option<String>,
    branch: Option<String>,
    update: Option<String>,
    ignore: Option<String>,
}

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let args = positionals(&parsed);
    let command = args
        .first()
        .map(|arg| arg.to_string_lossy().into_owned())
        .unwrap_or_else(|| "status".to_owned());
    if args.is_empty() && parsed.is_set("recursive") {
        return Err(Error::Exit(
            1,
            "usage: git submodule [--quiet] <command> [<options>]\n".to_owned(),
        ));
    }
    let operands = &args[usize::from(!args.is_empty())..];
    let repo = Repository::discover()?;
    let root = require_worktree(&repo)?.to_path_buf();
    let modules = read_submodules(&repo, &root)?;
    match command.as_str() {
        "status" => status(&repo, &root, &modules, operands, parsed.is_set("cached")),
        "init" => init(
            &repo,
            &root,
            &modules,
            operands,
            parsed.is_set("quiet"),
            parsed.is_set("recursive"),
        ),
        "update" => update(&repo, &root, &modules, operands, &parsed),
        "add" => add(&repo, &root, &modules, operands, &parsed),
        "set-url" => set_url(&repo, &root, &modules, operands),
        "set-branch" => set_branch(&repo, &root, &modules, operands, &parsed),
        "sync" => sync(
            &repo,
            &root,
            &modules,
            operands,
            parsed.is_set("recursive"),
            parsed.is_set("quiet"),
        ),
        "deinit" => deinit(
            &repo,
            &root,
            &modules,
            operands,
            parsed.is_set("all"),
            parsed.is_set("force"),
            parsed.is_set("quiet"),
        ),
        "foreach" => foreach(
            &repo,
            &root,
            &modules,
            operands,
            parsed.is_set("recursive"),
            parsed.is_set("quiet"),
        ),
        "summary" => summary(
            &repo,
            &root,
            &modules,
            operands,
            parsed.is_set("cached"),
            parsed.is_set("files"),
            parsed.integer("summary-limit"),
        ),
        "absorbgitdirs" => absorb_gitdirs(&repo, &root, &modules, operands),
        other => Err(Error::Exit(
            1,
            format!("error: unknown subcommand: {other}\n"),
        )),
    }
}

fn positionals(parsed: &ParsedArgs) -> Vec<OsString> {
    let mut out = Vec::new();
    let mut separator = false;
    for token in &parsed.ordered {
        match token {
            ParsedToken::Argument(arg) if arg == "--" && !separator && !out.is_empty() => {
                separator = true
            }
            ParsedToken::Argument(arg) if arg == "--" && !separator => out.push(arg.clone()),
            ParsedToken::Argument(arg) => out.push(arg.clone()),
            ParsedToken::Option(_) => {}
        }
    }
    out
}

pub(super) fn ignore_settings(repo: &Repository, root: &Path) -> Result<BTreeMap<Vec<u8>, String>> {
    Ok(read_submodules(repo, root)?
        .into_iter()
        .filter_map(|module| module.ignore.map(|ignore| (module.path, ignore)))
        .collect())
}

fn read_submodules(_repo: &Repository, root: &Path) -> Result<Vec<Submodule>> {
    let path = root.join(".gitmodules");
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    if !metadata.file_type().is_file() {
        return Err(Error::fatal(".gitmodules must be a regular file"));
    }
    let text = fs::read_to_string(&path)?;
    let config = Config::parse(&text, path.display().to_string(), "worktree")?;
    let mut modules = BTreeMap::<String, Submodule>::new();
    for entry in &config.entries {
        if !entry.section.eq_ignore_ascii_case("submodule") {
            continue;
        }
        let Some(name) = entry.subsection.as_ref() else {
            continue;
        };
        let module = modules.entry(name.clone()).or_insert_with(|| Submodule {
            name: name.clone(),
            path: Vec::new(),
            url: None,
            branch: None,
            update: None,
            ignore: None,
        });
        match entry.key.to_ascii_lowercase().as_str() {
            "path" => module.path = entry.value_or_true().as_bytes().to_vec(),
            "url" => module.url = entry.value.clone(),
            "branch" => module.branch = entry.value.clone(),
            "update" => module.update = entry.value.clone(),
            "ignore" => module.ignore = entry.value.clone(),
            _ => {}
        }
    }
    for module in modules.values() {
        if !module.path.is_empty() {
            validate_module_path(&module.path)?;
        }
        validate_module_name(&module.name)?;
    }
    Ok(modules.into_values().collect())
}

fn validate_module_name(name: &str) -> Result<()> {
    let unsafe_component = name
        .split(['/', '\\'])
        .any(|component| component.is_empty() || component == "." || component == "..");
    if name.is_empty()
        || name.starts_with('/')
        || name.starts_with('\\')
        || name.ends_with('/')
        || name.ends_with('\\')
        || name.contains('\0')
        || name.chars().any(char::is_control)
        || unsafe_component
    {
        return Err(Error::fatal(format!(
            "invalid submodule name '{name}': .gitmodules"
        )));
    }
    Ok(())
}

fn ensure_no_symlink_path(root: &Path, path: &[u8]) -> Result<()> {
    let text =
        std::str::from_utf8(path).map_err(|_| Error::fatal("submodule path is not valid UTF-8"))?;
    let mut current = root.to_path_buf();
    let components = text.split('/').collect::<Vec<_>>();
    for (index, component) in components.iter().enumerate() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(Error::fatal(format!(
                    "refusing to access submodule path '{}' through a symlink",
                    String::from_utf8_lossy(path)
                )));
            }
            Ok(metadata) if index + 1 < components.len() && !metadata.is_dir() => {
                return Err(Error::fatal(format!(
                    "submodule path '{}' has a non-directory parent",
                    String::from_utf8_lossy(path)
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn validate_module_path(path: &[u8]) -> Result<()> {
    let text = std::str::from_utf8(path)
        .map_err(|_| Error::fatal("invalid submodule path in .gitmodules"))?;
    let candidate = Path::new(text);
    if text.is_empty()
        || candidate.is_absolute()
        || candidate.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
        || text.split('/').any(|part| part == "..")
    {
        return Err(Error::fatal(format!(
            "invalid submodule path '{text}' in .gitmodules"
        )));
    }
    Ok(())
}

fn indexed_gitlinks(repo: &Repository) -> Result<Vec<IndexEntry>> {
    Ok(repo
        .read_index()?
        .entries
        .into_iter()
        .filter(|entry| entry.stage() == 0 && entry.mode & 0o170000 == 0o160000)
        .collect())
}

fn module_for_path<'a>(modules: &'a [Submodule], path: &[u8]) -> Option<&'a Submodule> {
    modules.iter().find(|module| module.path == path)
}

fn selected<'a>(entries: &'a [IndexEntry], operands: &[OsString]) -> Result<Vec<&'a IndexEntry>> {
    if operands.is_empty() {
        return Ok(entries.iter().collect());
    }
    let repo = Repository::discover()?;
    let root = require_worktree(&repo)?;
    let cwd = std::env::current_dir()?;
    let cwd_prefix = cwd.strip_prefix(root).unwrap_or(Path::new(""));
    let mut wanted = Vec::new();
    for arg in operands {
        let input = Path::new(arg);
        let path = if input.is_absolute() {
            input
                .strip_prefix(root)
                .map_err(|_| {
                    Error::Exit(
                        1,
                        format!(
                            "error: pathspec '{}' did not match any file(s) known to git\\n",
                            arg.to_string_lossy()
                        ),
                    )
                })?
                .to_path_buf()
        } else {
            cwd_prefix.join(input)
        };
        let normalized = lexical_normalize(&path);
        if normalized.components().any(|part| {
            matches!(
                part,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            return Err(Error::Exit(
                1,
                format!(
                    "error: pathspec '{}' did not match any file(s) known to git\\n",
                    arg.to_string_lossy()
                ),
            ));
        }
        wanted.push(os_bytes(normalized.as_os_str()).to_vec());
    }
    let chosen = entries
        .iter()
        .filter(|entry| {
            wanted.iter().any(|path| {
                if path.is_empty() || entry.path.as_slice() == path {
                    return true;
                }
                let mut prefix = path.clone();
                prefix.push(b'/');
                entry.path.starts_with(&prefix)
            })
        })
        .collect::<Vec<_>>();
    if chosen.is_empty() {
        return Err(Error::Exit(
            1,
            format!(
                "error: pathspec '{}' did not match any file(s) known to git\n",
                operands[0].to_string_lossy()
            ),
        ));
    }
    Ok(chosen)
}

fn status(
    repo: &Repository,
    root: &Path,
    modules: &[Submodule],
    operands: &[OsString],
    cached: bool,
) -> Result<()> {
    let entries = indexed_gitlinks(repo)?;
    for entry in selected(&entries, operands)? {
        let module = module_for_path(modules, &entry.path);
        if module.is_none() {
            return Err(Error::Exit(
                1,
                format!(
                    "error: no submodule mapping found in .gitmodules for path '{}'",
                    String::from_utf8_lossy(&entry.path)
                ),
            ));
        }
        let full = worktree_path(root, &entry.path);
        let current = Repository::open_worktree(&full)
            .ok()
            .and_then(|sub| sub.resolve_ref("HEAD").ok());
        let prefix = if current.is_none() {
            '-'
        } else if current != Some(entry.oid) {
            '+'
        } else {
            ' '
        };
        let oid = if cached {
            entry.oid
        } else {
            current.unwrap_or(entry.oid)
        };
        let suffix = if cached {
            String::new()
        } else {
            description(&full)
        };
        println!("{prefix}{oid} {}{suffix}", display_path(root, &entry.path));
    }
    Ok(())
}

fn display_path(root: &Path, path: &[u8]) -> String {
    let absolute = worktree_path(root, path);
    let cwd = std::env::current_dir().unwrap_or_else(|_| root.to_path_buf());
    relative_path(&cwd, &absolute)
        .to_string_lossy()
        .into_owned()
}

fn description(path: &Path) -> String {
    Repository::open_worktree(path)
        .ok()
        .and_then(|repo| {
            let head = fs::read_to_string(repo.git_dir.join("HEAD")).ok()?;
            let branch = head.trim().strip_prefix("ref: refs/heads/")?;
            Some(format!(" (heads/{branch})"))
        })
        .unwrap_or_default()
}

fn init(
    repo: &Repository,
    root: &Path,
    modules: &[Submodule],
    operands: &[OsString],
    quiet: bool,
    recursive: bool,
) -> Result<()> {
    let entries = indexed_gitlinks(repo)?;
    let chosen = selected(&entries, operands)?;
    for entry in &chosen {
        let module = module_for_path(modules, &entry.path).ok_or_else(|| {
            Error::fatal(format!(
                "No url found for submodule path '{}' in .gitmodules",
                String::from_utf8_lossy(&entry.path)
            ))
        })?;
        init_entry(repo, root, module, entry, quiet)?;
    }
    if recursive {
        for entry in chosen {
            let full = worktree_path(root, &entry.path);
            if let Ok(child) = Repository::open_worktree(&full) {
                let child_root = child.worktree.clone().unwrap_or(full);
                let nested = read_submodules(&child, &child_root)?;
                init(&child, &child_root, &nested, &[], quiet, true)?;
            }
        }
    }
    Ok(())
}

fn init_entry(
    repo: &Repository,
    root: &Path,
    module: &Submodule,
    entry: &IndexEntry,
    quiet: bool,
) -> Result<()> {
    let url = module.url.as_deref().ok_or_else(|| {
        Error::fatal(format!(
            "No url found for submodule path '{}' in .gitmodules",
            String::from_utf8_lossy(&entry.path)
        ))
    })?;
    validate_url(url)?;
    let key = format!("submodule.{}.url", module.name);
    let config = Config::read_all(Some(repo))?;
    if config.value(&key).is_none() {
        let resolved = resolve_relative_url(repo, root, url)?;
        append_config(
            &repo.common_dir.join("config"),
            &module.name,
            "active",
            "true",
        )?;
        append_config(
            &repo.common_dir.join("config"),
            &module.name,
            "url",
            &resolved,
        )?;
        if !quiet {
            eprintln!(
                "Submodule '{}' ({resolved}) registered for path '{}'",
                module.name,
                String::from_utf8_lossy(&module.path)
            );
        }
    }
    if let Some(update) = module
        .update
        .as_deref()
        .filter(|value| !value.starts_with('!'))
    {
        let config = Config::read_all(Some(repo))?;
        if config
            .value(&format!("submodule.{}.update", module.name))
            .is_none()
        {
            append_config(
                &repo.common_dir.join("config"),
                &module.name,
                "update",
                update,
            )?;
        }
    }
    Ok(())
}

fn update(
    repo: &Repository,
    root: &Path,
    modules: &[Submodule],
    operands: &[OsString],
    parsed: &ParsedArgs,
) -> Result<()> {
    update_impl(
        repo,
        root,
        modules,
        operands,
        parsed.is_set("init"),
        parsed.is_set("recursive"),
        parsed.is_set("remote"),
        parsed.is_set("force"),
        parsed.is_set("quiet"),
    )
}

pub(super) fn recurse_update(
    repo: &Repository,
    root: &Path,
    recursive: bool,
    quiet: bool,
) -> Result<()> {
    let modules = read_submodules(repo, root)?;
    update_impl(
        repo,
        root,
        &modules,
        &[],
        true,
        recursive,
        false,
        false,
        quiet,
    )
}

#[allow(clippy::too_many_arguments)] // Update behavior is a direct projection of submodule's independent CLI flags.
fn update_impl(
    repo: &Repository,
    root: &Path,
    modules: &[Submodule],
    operands: &[OsString],
    initialize: bool,
    recursive: bool,
    remote: bool,
    force: bool,
    quiet: bool,
) -> Result<()> {
    let entries = indexed_gitlinks(repo)?;
    if entries.is_empty() {
        return Ok(());
    }
    let chosen = selected(&entries, operands)?
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    for entry in &chosen {
        ensure_no_symlink_path(root, &entry.path)?;
    }
    if initialize {
        for entry in &chosen {
            let module = module_for_path(modules, &entry.path).ok_or_else(|| {
                Error::fatal(format!(
                    "No url found for submodule path '{}' in .gitmodules",
                    String::from_utf8_lossy(&entry.path)
                ))
            })?;
            init_entry(repo, root, module, entry, true)?;
        }
    }
    let config = Config::read_all(Some(repo))?;
    for entry in chosen {
        let Some(module) = module_for_path(modules, &entry.path) else {
            if !quiet {
                eprintln!(
                    "Submodule path '{}' is not initialized",
                    display_path(root, &entry.path)
                );
            }
            continue;
        };
        let gitlink_path = worktree_path(root, &entry.path);
        let initialized = config
            .value(&format!("submodule.{}.url", module.name))
            .is_some();
        if !initialized {
            if !quiet {
                eprintln!(
                    "Submodule path '{}' is not initialized",
                    String::from_utf8_lossy(&entry.path)
                );
            }
            continue;
        }
        let target = if remote {
            if let Some(branch) = config
                .value(&format!("submodule.{}.branch", module.name))
                .or(module.branch.as_deref())
            {
                let child = Repository::open_worktree(&gitlink_path).ok();
                child
                    .and_then(|child| {
                        child
                            .resolve_ref(&format!("refs/remotes/origin/{branch}"))
                            .ok()
                    })
                    .unwrap_or(entry.oid)
            } else {
                entry.oid
            }
        } else {
            entry.oid
        };
        let url = config
            .value(&format!("submodule.{}.url", module.name))
            .unwrap_or("");
        validate_url(url)?;
        if !gitlink_path.join(".git").exists() {
            eprintln!(
                "warning: could not look up configuration 'remote.origin.url'. Assuming this repository is its own authoritative upstream."
            );
            let source = local_source_path(repo, root, url)?;
            install_submodule(repo, root, module, &source, &gitlink_path, target, force)?;
            eprintln!(
                "Submodule '{}' ({}) registered for path '{}'",
                module.name,
                canonical_display(&source),
                String::from_utf8_lossy(&entry.path)
            );
        } else {
            let child = Repository::open_worktree(&gitlink_path)?;
            if !child.read_object(&target).is_ok() {
                let source_path = local_source_path(repo, root, url)?;
                let source = Repository::open_worktree(&source_path)
                    .or_else(|_| Repository::open(source_path, None))?;
                copy_objects_and_refs(&source, &child)?;
            }
            if child.read_object(&target).is_err() {
                return Err(Error::fatal(format!(
                    "Fetched in submodule path '{}', but it did not contain {target}. Direct fetching of that commit failed.",
                    String::from_utf8_lossy(&entry.path)
                )));
            }
            checkout_submodule(&child, target, force)?;
        }
        if recursive && let Ok(child) = Repository::open_worktree(&gitlink_path) {
            let child_root = child
                .worktree
                .clone()
                .unwrap_or_else(|| gitlink_path.clone());
            let nested = read_submodules(&child, &child_root)?;
            update_impl(
                &child,
                &child_root,
                &nested,
                &[],
                true,
                true,
                remote,
                force,
                quiet,
            )?;
        }
        if !quiet {
            println!(
                "Submodule path '{}': checked out '{target}'",
                String::from_utf8_lossy(&entry.path)
            );
        }
    }
    Ok(())
}

fn add(
    repo: &Repository,
    root: &Path,
    modules: &[Submodule],
    operands: &[OsString],
    parsed: &ParsedArgs,
) -> Result<()> {
    if operands.is_empty() {
        return Err(Error::Usage(format!("error: pathspec required\n{USAGE}")));
    }
    let url = operands[0].to_string_lossy().into_owned();
    validate_url(&url)?;
    let raw_path = operands
        .get(1)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| {
            Path::new(&url)
                .file_stem()
                .or_else(|| Path::new(&url).file_name())
                .unwrap_or_default()
                .to_string_lossy()
                .trim_end_matches(".git")
                .to_owned()
        });
    let cwd = std::env::current_dir()?;
    let cwd_prefix = cwd.strip_prefix(root).unwrap_or(Path::new(""));
    let raw_path = Path::new(&raw_path);
    if raw_path.is_absolute() {
        return Err(Error::fatal(format!(
            "'{}' is not a valid submodule path",
            raw_path.display()
        )));
    }
    let root_relative = cwd_prefix.join(raw_path);
    let path = normalize_add_path(&root_relative.to_string_lossy())?;
    let name = parsed
        .value("name")
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.clone());
    validate_module_name(&name)?;
    if modules.iter().any(|m| {
        m.name == name && !m.path.is_empty() && m.path != path.as_bytes() && !parsed.is_set("force")
    }) {
        return Err(Error::fatal(format!(
            "A git directory for '{}' is found locally with remote(s):\n  origin\t{}\nIf you want to reuse this local git directory instead of cloning again from\n  {}\nuse the '--force' option. If the local git directory is not the correct repo\nor you are unsure what this means choose another name with the '--name' option.",
            name, url, url
        )));
    }
    validate_module_path(path.as_bytes())?;
    let source = add_source_path(&url)?;
    let source_repo = Repository::open_worktree(&source)
        .or_else(|_| Repository::open(source.clone(), None))
        .map_err(|_| Error::fatal(format!("repository '{}' does not exist", url)))?;
    if source_repo.hash != repo.hash {
        return Err(Error::fatal(
            "cannot add a submodule of a different hash algorithm",
        ));
    }
    let target = source_repo
        .resolve_ref("HEAD")
        .map_err(|_| Error::fatal(format!("'{}' does not have a commit checked out", url)))?;
    let full = root.join(&path);
    if full.exists() && !full.join(".git").exists() && !parsed.is_set("force") {
        return Err(Error::fatal(format!(
            "'{path}' already exists in the index"
        )));
    }
    let module = Submodule {
        name: name.clone(),
        path: path.as_bytes().to_vec(),
        url: Some(url.clone()),
        branch: parsed
            .value("branch")
            .map(|v| v.to_string_lossy().into_owned()),
        update: None,
        ignore: None,
    };
    install_submodule(
        repo,
        root,
        &module,
        &source,
        &full,
        target,
        parsed.is_set("force"),
    )?;
    append_config(&root.join(".gitmodules"), &name, "path", &path)?;
    append_config(&root.join(".gitmodules"), &name, "url", &url)?;
    append_config(&repo.common_dir.join("config"), &name, "url", &url)?;
    if let Some(branch) = module.branch.as_deref() {
        append_config(&root.join(".gitmodules"), &name, "branch", branch)?;
    }
    let mut index = repo.read_index()?;
    index.insert(gitlink_entry(&path, target)?)?;
    stage_file(repo, root, &mut index, b".gitmodules")?;
    repo.write_index(&index)?;
    if !parsed.is_set("quiet") {
        println!("Adding existing repo at '{}' to the index", path);
    }
    Ok(())
}

fn set_url(
    repo: &Repository,
    root: &Path,
    modules: &[Submodule],
    operands: &[OsString],
) -> Result<()> {
    if operands.len() != 2 {
        return Err(Error::Usage(format!(
            "error: path and url required\n{USAGE}"
        )));
    }
    let module = find_module(modules, &operands[0])?;
    let url = operands[1].to_string_lossy();
    validate_url(&url)?;
    append_config(&root.join(".gitmodules"), &module.name, "url", &url)?;
    append_config(&repo.common_dir.join("config"), &module.name, "url", &url)?;
    let child = worktree_path(root, &module.path);
    if let Ok(sub) = Repository::open_worktree(&child) {
        append_remote_url(&sub, &url)?;
    }
    Ok(())
}

fn set_branch(
    _repo: &Repository,
    root: &Path,
    modules: &[Submodule],
    operands: &[OsString],
    parsed: &ParsedArgs,
) -> Result<()> {
    let module_arg = operands
        .last()
        .ok_or_else(|| Error::Usage(format!("error: path required\n{USAGE}")))?;
    let module = find_module(modules, module_arg)?;
    if parsed.is_set("default") {
        unset_config_value(&root.join(".gitmodules"), &module.name, "branch")?;
    } else {
        let branch = parsed.value("branch").ok_or_else(|| {
            Error::Usage(format!("error: --branch or --default is required\n{USAGE}"))
        })?;
        append_config(
            &root.join(".gitmodules"),
            &module.name,
            "branch",
            &branch.to_string_lossy(),
        )?;
    }
    Ok(())
}

fn sync(
    repo: &Repository,
    root: &Path,
    modules: &[Submodule],
    operands: &[OsString],
    recursive: bool,
    quiet: bool,
) -> Result<()> {
    let entries = indexed_gitlinks(repo)?;
    for entry in selected(&entries, operands)? {
        let Some(module) = module_for_path(modules, &entry.path) else {
            continue;
        };
        let Some(url) = module.url.as_deref() else {
            continue;
        };
        let config = Config::read_all(Some(repo))?;
        if config
            .value(&format!("submodule.{}.url", module.name))
            .is_none()
        {
            continue;
        }
        let resolved = resolve_relative_url(repo, root, url)?;
        append_config(
            &repo.common_dir.join("config"),
            &module.name,
            "url",
            &resolved,
        )?;
        let full = worktree_path(root, &entry.path);
        if let Ok(child) = Repository::open_worktree(&full) {
            append_remote_url(&child, &resolved)?;
            if !quiet {
                println!(
                    "Synchronizing submodule url for '{}'",
                    String::from_utf8_lossy(&entry.path)
                );
            }
            if recursive {
                let child_root = child.worktree.clone().unwrap_or(full);
                let nested = read_submodules(&child, &child_root)?;
                sync(&child, &child_root, &nested, &[], true, quiet)?;
            }
        }
    }
    Ok(())
}

fn deinit(
    repo: &Repository,
    root: &Path,
    modules: &[Submodule],
    operands: &[OsString],
    all: bool,
    force: bool,
    quiet: bool,
) -> Result<()> {
    if operands.is_empty() && !all {
        return Err(Error::Usage(format!(
            "error: deinit requires path(s) or --all\n{USAGE}"
        )));
    }
    let entries = indexed_gitlinks(repo)?;
    let chosen = if all {
        entries.iter().collect::<Vec<_>>()
    } else {
        selected(&entries, operands)?
    };
    for entry in chosen {
        let Some(module) = module_for_path(modules, &entry.path) else {
            continue;
        };
        let full = worktree_path(root, &entry.path);
        let had_worktree = full.exists();
        let local_config = Config::read_all(Some(repo))?;
        let registered = local_config.value(&format!("submodule.{}.url", module.name));
        if full.exists() {
            if !force {
                if let Ok(sub) = Repository::open_worktree(&full) {
                    let head_changed = sub.resolve_ref("HEAD").is_ok_and(|head| head != entry.oid);
                    let dirty = sub.status_snapshot("all", false)?.items.iter().any(|item| {
                        item.untracked || item.index_status != ' ' || item.worktree_status != ' '
                    });
                    if head_changed || dirty {
                        return Err(Error::fatal(format!(
                            "Submodule '{}' contains modified content",
                            display_path(root, &entry.path)
                        )));
                    }
                } else if fs::read_dir(&full).is_ok_and(|mut iter| {
                    iter.any(|item| item.is_ok_and(|item| item.file_name() != ".git"))
                }) {
                    return Err(Error::fatal(format!(
                        "Submodule '{}' contains modified content",
                        display_path(root, &entry.path)
                    )));
                }
            }
            fs::remove_dir_all(&full)?;
        }
        if let Some(url) = registered.filter(|_| !quiet) {
            println!(
                "Submodule '{}' ({url}) unregistered for path '{}'",
                module.name,
                display_path(root, &entry.path)
            );
        }
        remove_config_section(&repo.common_dir.join("config"), &module.name)?;
        let module_gitdir = repo.common_dir.join("modules").join(&module.name);
        if module_gitdir.is_dir() {
            unset_section_key(&module_gitdir.join("config"), "core", None, "worktree")?;
        }
        if !quiet && had_worktree {
            println!("Cleared directory '{}'", display_path(root, &entry.path));
        }
    }
    Ok(())
}

fn foreach(
    repo: &Repository,
    root: &Path,
    modules: &[Submodule],
    operands: &[OsString],
    recursive: bool,
    quiet: bool,
) -> Result<()> {
    let command = operands
        .first()
        .ok_or_else(|| Error::Usage(format!("error: command required\n{USAGE}")))?
        .to_string_lossy()
        .into_owned();
    let entries = indexed_gitlinks(repo)?;
    let mut status = 0;
    for entry in selected(&entries, &[])? {
        let Some(module) = module_for_path(modules, &entry.path) else {
            continue;
        };
        let full = worktree_path(root, &entry.path);
        if !Repository::open_worktree(&full).is_ok() {
            continue;
        }
        if !quiet {
            println!("Entering '{}'", String::from_utf8_lossy(&entry.path));
        }
        let child = Command::new("sh")
            .arg("-c")
            .arg(&command)
            .current_dir(&full)
            .env("name", &module.name)
            .env("sm_path", String::from_utf8_lossy(&entry.path).as_ref())
            .env("path", String::from_utf8_lossy(&entry.path).as_ref())
            .env("displaypath", String::from_utf8_lossy(&entry.path).as_ref())
            .env("sha1", entry.oid.to_hex())
            .env("toplevel", root)
            .status()?;
        if !child.success() {
            status = child.code().unwrap_or(1);
            break;
        }
        if recursive {
            let child_repo = Repository::open_worktree(&full)?;
            let nested = read_submodules(&child_repo, &full)?;
            foreach(
                &child_repo,
                &full,
                &nested,
                &[OsString::from(command.clone())],
                true,
                quiet,
            )?;
        }
    }
    if status != 0 {
        return Err(Error::Exit(status, String::new()));
    }
    let _ = repo;
    Ok(())
}

fn summary(
    repo: &Repository,
    root: &Path,
    _modules: &[Submodule],
    operands: &[OsString],
    cached: bool,
    files: bool,
    limit: Option<i64>,
) -> Result<()> {
    if cached && files {
        return Err(Error::fatal("--cached and --files are mutually exclusive"));
    }
    let base_name = if files {
        None
    } else {
        operands.first().and_then(|arg| {
            let value = arg.to_string_lossy();
            ori_core::revision::resolve(repo, &format!("{value}^{{commit}}"))
                .ok()
                .map(|_| value.into_owned())
        })
    };
    let paths = if base_name.is_some() {
        &operands[1..]
    } else {
        operands
    };
    let (old_entries, mut new_entries) = if files {
        (repo.read_index()?.entries, repo.read_index()?.entries)
    } else {
        let old = repo
            .read_tree_entries(base_name.as_deref().unwrap_or("HEAD"))
            .unwrap_or_default();
        (old, repo.read_index()?.entries)
    };
    let old = old_entries
        .into_iter()
        .map(|entry| (entry.path.clone(), entry))
        .collect::<BTreeMap<_, _>>();
    let mut new = new_entries
        .drain(..)
        .map(|entry| (entry.path.clone(), entry))
        .collect::<BTreeMap<_, _>>();
    if !cached {
        let paths = new.keys().cloned().collect::<Vec<_>>();
        for path in paths {
            let full = worktree_path(root, &path);
            if let Some(entry) = new.get_mut(&path) {
                if let Ok(child) = Repository::open_worktree(&full) {
                    if let Ok(oid) = child.resolve_ref("HEAD") {
                        entry.mode = 0o160000;
                        entry.oid = oid;
                    }
                } else if let Ok((data, mode, _)) =
                    ori_core::worktree::read_worktree_file(&full, true, true)
                {
                    entry.mode = mode;
                    entry.oid = GitObject {
                        kind: ObjectKind::Blob,
                        data,
                    }
                    .oid(repo.hash);
                } else {
                    new.remove(&path);
                }
            }
        }
    }
    let pseudo = old
        .values()
        .chain(new.values())
        .cloned()
        .collect::<Vec<_>>();
    let selected_paths = match selected(&pseudo, paths) {
        Ok(selected) => selected,
        Err(_) if paths.iter().any(|arg| arg == ".") => return Ok(()),
        Err(error) => return Err(error),
    };
    let allowed = selected_paths
        .into_iter()
        .map(|entry| entry.path.clone())
        .collect::<BTreeSet<_>>();
    let mut all_paths = old
        .keys()
        .chain(new.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    all_paths.retain(|path| allowed.contains(path));
    let max = limit
        .filter(|value| *value >= 0)
        .map(|value| value as usize)
        .unwrap_or(usize::MAX);
    for path in all_paths {
        let before = old.get(&path);
        let after = new.get(&path);
        if before.is_some_and(|a| after.is_some_and(|b| a.mode == b.mode && a.oid == b.oid)) {
            continue;
        }
        if before.is_none_or(|entry| entry.mode & 0o170000 != 0o160000)
            && after.is_none_or(|entry| entry.mode & 0o170000 != 0o160000)
        {
            continue;
        }
        let label = display_path(root, &path);
        if before.is_some_and(|entry| entry.mode & 0o170000 == 0o160000)
            && after.is_some_and(|entry| entry.mode & 0o170000 == 0o160000)
        {
            let from = before.unwrap().oid;
            let to = after.unwrap().oid;
            let child = Repository::open_worktree(&worktree_path(root, &path)).ok();
            let (forward, backward) = if let Some(child) = child.as_ref() {
                commit_difference(child, from, to)?
            } else {
                (Vec::new(), Vec::new())
            };
            let count = forward.len() + backward.len();
            println!(
                "* {label} {}...{}{}:",
                short_oid(from),
                short_oid(to),
                if count > 0 {
                    format!(" ({count})")
                } else {
                    String::new()
                }
            );
            if let Some(child) = child {
                if forward.is_empty()
                    && backward.is_empty()
                    && count == 0
                    && child.read_object(&from).is_err()
                {
                    println!("  Warn: {label} doesn't contain commit {from}");
                }
                let mut remaining = max;
                for (prefix, commits) in [(b">".as_slice(), forward), (b"<".as_slice(), backward)] {
                    for subject in commits.iter().take(remaining) {
                        println!("  {} {}", String::from_utf8_lossy(prefix), subject);
                    }
                    remaining = remaining.saturating_sub(commits.len());
                }
            }
            println!();
        } else {
            let before_sub = before.is_some_and(|entry| entry.mode & 0o170000 == 0o160000);
            let after_sub = after.is_some_and(|entry| entry.mode & 0o170000 == 0o160000);
            let from = before.map(|entry| entry.oid);
            let to = after.map(|entry| entry.oid);
            if before.is_none() {
                println!(
                    "* {label} 0000000...{}{}:",
                    to.unwrap().to_hex().chars().take(7).collect::<String>(),
                    count_suffix(root, &path, to, max)
                );
            } else if after.is_none() {
                println!(
                    "* {label} {}...0000000:",
                    from.unwrap().to_hex().chars().take(7).collect::<String>()
                );
            } else {
                println!(
                    "* {label} {}({})->{}({}){}:",
                    from.unwrap().to_hex().chars().take(7).collect::<String>(),
                    if before_sub { "submodule" } else { "blob" },
                    to.unwrap().to_hex().chars().take(7).collect::<String>(),
                    if after_sub { "submodule" } else { "blob" },
                    count_suffix(root, &path, to, max)
                );
            }
            println!();
        }
    }
    Ok(())
}

fn short_oid(oid: ObjectId) -> String {
    oid.to_hex().chars().take(7).collect()
}

fn count_suffix(root: &Path, path: &[u8], target: Option<ObjectId>, _limit: usize) -> String {
    let Some(target) = target else {
        return String::new();
    };
    let Ok(child) = Repository::open_worktree(&worktree_path(root, path)) else {
        return String::new();
    };
    let mut current = target;
    let mut count = 0usize;
    let mut seen = BTreeSet::new();
    while seen.insert(current) {
        let Ok(object) = child.read_object(&current) else {
            break;
        };
        let Ok(commit) = ori_core::object::typed::Commit::parse(&object.data, child.hash) else {
            break;
        };
        count += 1;
        let Some(parent) = commit.parents.first() else {
            break;
        };
        current = *parent;
    }
    if count == 0 {
        String::new()
    } else {
        format!(" ({count})")
    }
}

pub(super) fn commit_difference(
    repo: &Repository,
    from: ObjectId,
    to: ObjectId,
) -> Result<(Vec<String>, Vec<String>)> {
    fn walk(repo: &Repository, start: ObjectId, stop: ObjectId) -> Result<Option<Vec<String>>> {
        let mut current = start;
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        while current != stop && seen.insert(current) {
            let object = repo.read_object(&current)?;
            let commit = ori_core::object::typed::Commit::parse(&object.data, repo.hash)?;
            out.push(commit_subject(&commit));
            let Some(parent) = commit.parents.first() else {
                return Ok(None);
            };
            current = *parent;
        }
        Ok((current == stop).then_some(out))
    }
    if from.is_null() {
        return Ok((history_from(repo, to)?, Vec::new()));
    }
    if to.is_null() {
        return Ok((Vec::new(), history_from(repo, from)?));
    }
    if let Some(forward) = walk(repo, to, from)? {
        return Ok((forward, Vec::new()));
    }
    if let Some(backward) = walk(repo, from, to)? {
        return Ok((Vec::new(), backward));
    }
    let ancestors = |start: ObjectId| -> Result<Vec<ObjectId>> {
        let mut ids = Vec::new();
        let mut current = start;
        let mut seen = BTreeSet::new();
        while seen.insert(current) {
            let object = repo.read_object(&current)?;
            let commit = ori_core::object::typed::Commit::parse(&object.data, repo.hash)?;
            ids.push(current);
            let Some(parent) = commit.parents.first() else {
                break;
            };
            current = *parent;
        }
        Ok(ids)
    };
    let from_chain = ancestors(from)?;
    let to_chain = ancestors(to)?;
    let common = from_chain
        .iter()
        .find(|oid| to_chain.contains(oid))
        .copied();
    if let Some(common) = common {
        let forward = walk(repo, to, common)?.unwrap_or_default();
        let backward = walk(repo, from, common)?.unwrap_or_default();
        return Ok((forward, backward));
    }
    Ok((Vec::new(), Vec::new()))
}

fn commit_subject(commit: &ori_core::object::typed::Commit) -> String {
    let subject = commit
        .message
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    let encoding = commit
        .extra_headers
        .iter()
        .find_map(|header| header.strip_prefix(b"encoding "));
    if encoding.is_some_and(|value| {
        value.eq_ignore_ascii_case(b"ISO-8859-1") || value.eq_ignore_ascii_case(b"ISO8859-1")
    }) {
        subject.iter().map(|byte| char::from(*byte)).collect()
    } else {
        String::from_utf8_lossy(subject).into_owned()
    }
}

fn history_from(repo: &Repository, start: ObjectId) -> Result<Vec<String>> {
    let mut current = start;
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    while seen.insert(current) {
        let object = repo.read_object(&current)?;
        let commit = ori_core::object::typed::Commit::parse(&object.data, repo.hash)?;
        out.push(commit_subject(&commit));
        let Some(parent) = commit.parents.first() else {
            break;
        };
        current = *parent;
    }
    Ok(out)
}

fn absorb_gitdirs(
    repo: &Repository,
    root: &Path,
    modules: &[Submodule],
    operands: &[OsString],
) -> Result<()> {
    let entries = indexed_gitlinks(repo)?;
    for entry in selected(&entries, operands)? {
        let full = worktree_path(root, &entry.path);
        let Ok(child) = Repository::open_worktree(&full) else {
            continue;
        };
        if child.git_dir != child.common_dir {
            continue;
        }
        let module = module_for_path(modules, &entry.path)
            .cloned()
            .unwrap_or_else(|| Submodule {
                name: String::from_utf8_lossy(&entry.path).into_owned(),
                path: entry.path.clone(),
                url: None,
                branch: None,
                update: None,
                ignore: None,
            });
        let destination = repo.common_dir.join("modules").join(&module.name);
        if destination.exists() {
            continue;
        }
        fs::create_dir_all(destination.parent().unwrap())?;
        fs::rename(&child.git_dir, &destination)?;
        link_gitdir(&destination, &full)?;
        append_worktree_config(&destination, &full)?;
    }
    Ok(())
}

fn find_module<'a>(modules: &'a [Submodule], path: &OsStr) -> Result<&'a Submodule> {
    let bytes = os_bytes(path);
    modules
        .iter()
        .find(|module| module.path == bytes || module.name.as_bytes() == bytes)
        .ok_or_else(|| {
            Error::fatal(format!(
                "path '{}' is not a submodule",
                path.to_string_lossy()
            ))
        })
}

fn normalize_add_path(input: &str) -> Result<String> {
    let mut output = Vec::new();
    for component in Path::new(input).components() {
        match component {
            Component::CurDir => {}
            Component::Normal(value) => output.push(value.to_string_lossy().into_owned()),
            Component::ParentDir if !output.is_empty() => {
                output.pop();
            }
            _ => {
                return Err(Error::fatal(format!(
                    "'{input}' is not a valid submodule path"
                )));
            }
        }
    }
    if output.is_empty() {
        return Err(Error::fatal("submodule path is empty"));
    }
    Ok(output.join("/"))
}

fn validate_url(url: &str) -> Result<()> {
    if url.is_empty() || url.starts_with('-') || url.contains('\0') || url.contains('\n') {
        return Err(Error::fatal(format!("invalid submodule URL: {url}")));
    }
    if url.starts_with("ext::") || url.contains("::") {
        return Err(Error::fatal("external remote helpers are disabled"));
    }
    Ok(())
}

fn resolve_relative_url(repo: &Repository, root: &Path, url: &str) -> Result<String> {
    validate_url(url)?;
    if !(url.starts_with("./") || url.starts_with("../")) {
        return Ok(url.to_owned());
    }
    let config = Config::read_all(Some(repo))?;
    let Some(origin) = config.value("remote.origin.url") else {
        return Ok(lexical_normalize(&root.join(url))
            .to_string_lossy()
            .into_owned());
    };
    if let Some((scheme, rest)) = origin.split_once("://") {
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let joined = normalize_url_path(&format!("/{path}/{url}"));
        return Ok(format!("{scheme}://{authority}{joined}"));
    }
    if let Some((authority, path)) = origin.rsplit_once(':')
        && !authority.contains('/')
        && !path.contains("://")
    {
        return Ok(format!(
            "{authority}:{}",
            normalize_url_path(&format!("{path}/{url}"))
        ));
    }
    Ok(lexical_normalize(&PathBuf::from(origin).join(url))
        .to_string_lossy()
        .into_owned())
}

fn normalize_url_path(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    format!("{}{}", if absolute { "/" } else { "" }, parts.join("/"))
}

fn add_source_path(url: &str) -> Result<PathBuf> {
    validate_url(url)?;
    let local = url.strip_prefix("file://").unwrap_or(url);
    if local.contains("://")
        || (local.contains(':')
            && !local.starts_with('/')
            && !local.starts_with("./")
            && !local.starts_with("../"))
    {
        return Err(Error::fatal(format!("repository '{}' does not exist", url)));
    }
    let path = absolute_path(&std::env::current_dir()?, Path::new(local));
    fs::canonicalize(&path)
        .map_err(|_| Error::fatal(format!("repository '{}' does not exist", url)))
}

fn local_source_path(repo: &Repository, root: &Path, url: &str) -> Result<PathBuf> {
    validate_url(url)?;
    let local = url.strip_prefix("file://").unwrap_or(url);
    let resolved = if local.starts_with("./") || local.starts_with("../") {
        PathBuf::from(resolve_relative_url(repo, root, local)?)
    } else {
        PathBuf::from(local)
    };
    let resolved = absolute_path(root, &resolved);
    if !resolved.exists() {
        return Err(Error::fatal(format!("repository '{}' does not exist", url)));
    }
    let canonical = fs::canonicalize(&resolved)?;
    Ok(canonical)
}

fn canonical_display(path: &Path) -> String {
    fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string()
}

fn install_submodule(
    super_repo: &Repository,
    _root: &Path,
    module: &Submodule,
    source_path: &Path,
    worktree: &Path,
    target: ObjectId,
    force: bool,
) -> Result<()> {
    if worktree.exists() {
        if worktree.join(".git").exists() {
            if let Ok(existing) = Repository::open_worktree(worktree) {
                let gitdir = super_repo.common_dir.join("modules").join(&module.name);
                if existing.git_dir != gitdir {
                    if gitdir.exists() {
                        fs::remove_dir_all(&gitdir)?;
                    }
                    fs::create_dir_all(gitdir.parent().unwrap())?;
                    fs::rename(&existing.common_dir, &gitdir)?;
                    let gitdir = fs::canonicalize(&gitdir).unwrap_or(gitdir);
                    let worktree =
                        fs::canonicalize(worktree).unwrap_or_else(|_| worktree.to_path_buf());
                    link_gitdir(&gitdir, &worktree)?;
                    append_worktree_config(&gitdir, &worktree)?;
                    let child = Repository::open(gitdir, Some(worktree))?;
                    append_remote_url(&child, &canonical_display(source_path))?;
                    if child.resolve_ref("HEAD")? != target {
                        checkout_submodule(&child, target, true)?;
                    }
                }
                return Ok(());
            }
            return Err(Error::fatal(format!(
                "invalid submodule repository at '{}'",
                worktree.display()
            )));
        }
        if force {
            fs::remove_dir_all(worktree)?;
        } else if fs::read_dir(worktree).is_ok_and(|mut d| d.next().is_some()) {
            return Err(Error::fatal(format!(
                "destination path '{}' already exists and is not an empty directory",
                worktree.display()
            )));
        }
    }
    fs::create_dir_all(worktree)?;
    let source = Repository::open_worktree(source_path)
        .or_else(|_| Repository::open(source_path.to_path_buf(), None))?;
    let gitdir = super_repo.common_dir.join("modules").join(&module.name);
    if fs::canonicalize(&source.common_dir).ok() == fs::canonicalize(&gitdir).ok()
        && gitdir.exists()
    {
        let gitdir = fs::canonicalize(&gitdir).unwrap_or(gitdir);
        let worktree = fs::canonicalize(worktree).unwrap_or_else(|_| worktree.to_path_buf());
        link_gitdir(&gitdir, &worktree)?;
        append_worktree_config(&gitdir, &worktree)?;
        let child = Repository::open(gitdir, Some(worktree))?;
        append_remote_url(&child, &canonical_display(source_path))?;
        checkout_submodule(&child, target, true)?;
        return Ok(());
    }
    if gitdir.exists() {
        fs::remove_dir_all(&gitdir)?;
    }
    fs::create_dir_all(gitdir.parent().unwrap())?;
    copy_directory(&source.common_dir, &gitdir)?;
    seed_clone_metadata(&source, &gitdir)?;
    let gitdir = fs::canonicalize(&gitdir).unwrap_or(gitdir);
    let worktree = fs::canonicalize(worktree).unwrap_or_else(|_| worktree.to_path_buf());
    link_gitdir(&gitdir, &worktree)?;
    append_worktree_config(&gitdir, &worktree)?;
    let child = Repository::open(gitdir.clone(), Some(worktree.clone()))?;
    append_remote_url(&child, &canonical_display(source_path))?;
    if child.read_object(&target).is_err() {
        copy_objects_and_refs(&source, &child)?;
    }
    checkout_submodule(&child, target, true)?;
    Ok(())
}

fn copy_directory(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)?;
    for item in fs::read_dir(source)? {
        let item = item?;
        let from = item.path();
        let file_name = item.file_name();
        if file_name == "COMMIT_EDITMSG" {
            continue;
        }
        let to = destination.join(file_name);
        let kind = item.file_type()?;
        if kind.is_dir() {
            copy_directory(&from, &to)?;
        } else if kind.is_symlink() {
            let link = fs::read_link(&from)?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(link, to)?;
            #[cfg(not(unix))]
            {
                let _ = (link, to);
            }
        } else if kind.is_file() {
            fs::copy(from, to)?;
        }
    }
    Ok(())
}

fn seed_clone_metadata(source: &Repository, gitdir: &Path) -> Result<()> {
    let refs = source.enumerate_refs()?;
    let mut packed = String::from("# pack-refs with: peeled fully-peeled sorted \n");
    for (name, oid) in refs {
        if let Some(branch) = name.strip_prefix("refs/heads/") {
            packed.push_str(&format!("{oid} refs/remotes/origin/{branch}\n"));
        }
    }
    write_lockfile(&gitdir.join("packed-refs"), packed.as_bytes())?;
    if let Ok(head) = fs::read_to_string(source.git_dir.join("HEAD"))
        && let Some(branch) = head.trim().strip_prefix("ref: refs/heads/")
    {
        let remote_head = gitdir.join("refs/remotes/origin/HEAD");
        fs::create_dir_all(remote_head.parent().unwrap())?;
        write_lockfile(
            &remote_head,
            format!("ref: refs/remotes/origin/{branch}\n").as_bytes(),
        )?;
    }
    let logs = gitdir.join("logs/refs/remotes/origin");
    fs::create_dir_all(&logs)?;
    write_lockfile(&logs.join("HEAD"), b"")?;
    Ok(())
}

fn copy_objects_and_refs(source: &Repository, dest: &Repository) -> Result<()> {
    for source_dir in source.object_directories()? {
        let name = if source_dir == source.objects_dir() {
            dest.objects_dir()
        } else {
            dest.objects_dir().join("alternates-import")
        };
        copy_directory(&source_dir, &name)?;
    }
    for (name, oid) in source.enumerate_refs()? {
        let path = dest.common_dir.join(&name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        write_lockfile(&path, format!("{oid}\n").as_bytes())?;
    }
    Ok(())
}

pub(super) fn checkout_existing(worktree: &Path, target: ObjectId, force: bool) -> Result<bool> {
    let Ok(repo) = Repository::open_worktree(worktree) else {
        return Ok(false);
    };
    if repo.read_object(&target).is_err() {
        return Ok(false);
    }
    checkout_submodule(&repo, target, force)?;
    Ok(true)
}

fn checkout_submodule(repo: &Repository, target: ObjectId, force: bool) -> Result<()> {
    let root = repo
        .worktree
        .as_deref()
        .ok_or_else(|| Error::fatal("submodule has no work tree"))?;
    let mut index = repo.read_index()?;
    let old = index
        .entries
        .iter()
        .map(|entry| entry.path.clone())
        .collect::<BTreeSet<_>>();
    let entries = repo.read_tree_entries(&target.to_hex())?;
    let new = entries
        .iter()
        .map(|entry| entry.path.clone())
        .collect::<BTreeSet<_>>();
    for path in old.difference(&new) {
        let full = worktree_path(root, path);
        if full.is_file() || fs::symlink_metadata(&full).is_ok_and(|m| m.file_type().is_symlink()) {
            fs::remove_file(full)?;
        }
    }
    let mut output = Index::new(index.version, repo.hash)?;
    output.entries = entries;
    for entry in output.entries.clone() {
        if entry.mode & 0o170000 == 0o160000 {
            continue;
        }
        let full = worktree_path(root, &entry.path);
        let object = repo.read_object(&entry.oid)?;
        if !force && full.exists() {
            continue;
        }
        let content =
            repo.convert_worktree_content(&entry.path, &object.data, WorktreeConversion::Smudge)?;
        checkout_blob(&full, &entry, &content, true, force)?;
        if let Ok(metadata) = fs::symlink_metadata(&full) {
            let mut updated = entry;
            apply_stat(&mut updated, &metadata);
            output.remove(&updated.path, 0);
            output.insert(updated)?;
        }
    }
    repo.write_index(&output)?;
    repo.set_detached_head(target)?;
    index.entries.clear();
    Ok(())
}

fn gitlink_entry(path: &str, oid: ObjectId) -> Result<IndexEntry> {
    Ok(IndexEntry {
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
        path: path.as_bytes().to_vec(),
    })
}

fn stage_file(repo: &Repository, root: &Path, index: &mut Index, path: &[u8]) -> Result<()> {
    let full = worktree_path(root, path);
    let data = fs::read(&full)?;
    let oid = repo.write_object(&GitObject {
        kind: ObjectKind::Blob,
        data,
    })?;
    let metadata = fs::metadata(&full)?;
    let mut entry = IndexEntry {
        ctime_seconds: 0,
        ctime_nanoseconds: 0,
        mtime_seconds: 0,
        mtime_nanoseconds: 0,
        dev: 0,
        ino: 0,
        mode: 0o100644,
        uid: 0,
        gid: 0,
        size: 0,
        oid,
        flags: EntryFlags::default(),
        path: path.to_vec(),
    };
    apply_stat(&mut entry, &metadata);
    index.insert(entry)?;
    Ok(())
}

fn append_config(path: &Path, name: &str, key: &str, value: &str) -> Result<()> {
    let old = fs::read_to_string(path).unwrap_or_default();
    let mut new = old;
    if !new.is_empty() && !new.ends_with('\n') {
        new.push('\n');
    }
    new.push_str(&format!(
        "[submodule \"{}\"]\n\t{} = {}\n",
        escape_config(name),
        key,
        quote_config(value)
    ));
    write_lockfile(path, new.as_bytes())
}

fn append_remote_url(repo: &Repository, url: &str) -> Result<()> {
    let path = repo.common_dir.join("config");
    let old = fs::read_to_string(&path).unwrap_or_default();
    let mut new = old;
    if !new.is_empty() && !new.ends_with('\n') {
        new.push('\n');
    }
    new.push_str(&format!(
        "[remote \"origin\"]\n\turl = {}\n",
        quote_config(url)
    ));
    write_lockfile(&path, new.as_bytes())
}

fn quote_config(value: &str) -> String {
    if value
        .bytes()
        .any(|byte| byte.is_ascii_whitespace() || matches!(byte, b'"' | b'\\' | b'#' | b';'))
    {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        value.to_owned()
    }
}
fn escape_config(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn unset_config_value(path: &Path, name: &str, key: &str) -> Result<()> {
    let old = fs::read_to_string(path).unwrap_or_default();
    let target = format!("[submodule \"{}\"]", escape_config(name));
    let mut in_section = false;
    let mut output = String::new();
    for line in old.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_section = trimmed.eq_ignore_ascii_case(&target);
        }
        if in_section
            && trimmed
                .split(['=', ' ', '\t'])
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case(key))
        {
            continue;
        }
        output.push_str(line);
        output.push('\n');
    }
    write_lockfile(path, output.as_bytes())
}

fn unset_section_key(
    path: &Path,
    section: &str,
    subsection: Option<&str>,
    key: &str,
) -> Result<()> {
    let old = fs::read_to_string(path).unwrap_or_default();
    let target = subsection.map_or_else(
        || format!("[{section}]"),
        |sub| format!("[{section} \"{}\"]", escape_config(sub)),
    );
    let mut in_section = false;
    let mut output = String::new();
    for line in old.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_section = trimmed.eq_ignore_ascii_case(&target);
        }
        if in_section
            && trimmed
                .split(['=', ' ', '\t'])
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case(key))
        {
            continue;
        }
        output.push_str(line);
        output.push('\n');
    }
    write_lockfile(path, output.as_bytes())
}

fn remove_config_section(path: &Path, name: &str) -> Result<()> {
    let old = fs::read_to_string(path).unwrap_or_default();
    let target = format!("[submodule \"{}\"]", escape_config(name));
    let mut skip = false;
    let mut output = String::new();
    for line in old.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            skip = trimmed.eq_ignore_ascii_case(&target);
        }
        if !skip {
            output.push_str(line);
            output.push('\n');
        }
    }
    write_lockfile(path, output.as_bytes())
}

fn append_worktree_config(gitdir: &Path, worktree: &Path) -> Result<()> {
    let rel = relative_path(gitdir, worktree);
    let path = gitdir.join("config");
    let mut text = fs::read_to_string(&path).unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&format!(
        "[core]\n\tworktree = {}\n",
        quote_config(&rel.to_string_lossy())
    ));
    write_lockfile(&path, text.as_bytes())
}

fn link_gitdir(gitdir: &Path, worktree: &Path) -> Result<()> {
    let link = relative_path(worktree, gitdir);
    write_lockfile(
        &worktree.join(".git"),
        format!("gitdir: {}\n", link.display()).as_bytes(),
    )
}

fn relative_path(from: &Path, to: &Path) -> PathBuf {
    let from = fs::canonicalize(from).unwrap_or_else(|_| from.to_path_buf());
    let to = fs::canonicalize(to).unwrap_or_else(|_| to.to_path_buf());
    let a = from.components().collect::<Vec<_>>();
    let b = to.components().collect::<Vec<_>>();
    let common = a
        .iter()
        .zip(&b)
        .take_while(|(left, right)| left == right)
        .count();
    let mut path = PathBuf::new();
    for _ in common..a.len() {
        path.push("..");
    }
    for component in &b[common..] {
        path.push(component.as_os_str());
    }
    path
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::validate_module_name;

    #[test]
    fn validates_submodule_names_without_rejecting_nested_names() {
        assert!(validate_module_name("valid").is_ok());
        assert!(validate_module_name("valid/with/paths").is_ok());
        for name in ["../../modules/evil", "../foo", "/../foo", "foo/../bar"] {
            assert!(validate_module_name(name).is_err(), "accepted {name:?}");
        }
    }
}
