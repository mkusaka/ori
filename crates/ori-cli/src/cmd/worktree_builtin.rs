use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use ori_core::config::{Config, is_true, write_lockfile};
use ori_core::refs::{ExpectedValue, RefChange, RefValue};
use ori_core::repo::{Repository, absolute_path};
use ori_core::worktree::{WorktreeConversion, apply_stat, checkout_blob, worktree_path};
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git worktree add [-f] [--detach] [--checkout] [--lock [--reason <string>]]\n                        [--orphan] [(-b | -B) <new-branch>] <path> [<commit-ish>]\n   or: git worktree list [-v | --porcelain [-z]]\n   or: git worktree lock [--reason <string>] <worktree>\n   or: git worktree move <worktree> <new-path>\n   or: git worktree prune [-n] [-v] [--expire <expire>]\n   or: git worktree remove [-f] <worktree>\n   or: git worktree repair [<path>...]\n   or: git worktree unlock <worktree>\n";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::count(Some('f'), "force", false, "force the operation"),
    Opt::string(
        Some('b'),
        "branch",
        "new-branch",
        false,
        "create a new branch",
    ),
    Opt::string(
        Some('B'),
        "force-branch",
        "new-branch",
        false,
        "create or reset a branch",
    ),
    Opt::boolean(
        Some('d'),
        "detach",
        false,
        "detach HEAD at the named commit",
    ),
    Opt::boolean(None, "orphan", false, "create an empty unborn branch"),
    Opt::boolean(None, "checkout", true, "populate the working tree"),
    Opt::boolean(None, "lock", false, "keep the worktree locked"),
    Opt::string(
        None,
        "reason",
        "string",
        false,
        "reason for locking a worktree",
    ),
    Opt::boolean(None, "track", true, "set up tracking mode"),
    Opt::boolean(
        None,
        "guess-remote",
        true,
        "try to match a remote-tracking branch",
    ),
    Opt::boolean(
        None,
        "relative-paths",
        true,
        "link worktrees using relative paths",
    ),
    Opt::boolean(Some('q'), "quiet", false, "suppress progress reporting"),
    Opt::boolean(None, "porcelain", false, "machine-readable output"),
    Opt::boolean(Some('z'), "null", false, "terminate records with NUL"),
    Opt::boolean(Some('v'), "verbose", false, "show additional information"),
    Opt::boolean(Some('n'), "dry-run", false, "do not prune worktrees"),
    Opt::string(
        None,
        "expire",
        "time",
        false,
        "expire missing worktrees older than time",
    ),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        print!("{USAGE}");
        return Ok(());
    }
    let mut args = parsed.arguments.iter();
    let command = args.next().and_then(|arg| arg.to_str()).unwrap_or("list");
    let rest = args.map(|arg| arg.as_os_str()).collect::<Vec<_>>();
    let repo = Repository::discover()?;
    match command {
        "add" => add(&repo, &parsed, &rest),
        "list" => list(&repo, &parsed),
        "remove" => remove(&repo, &parsed, &rest),
        "prune" => prune(&repo, &parsed),
        "lock" => lock(&repo, &parsed, &rest),
        "unlock" => unlock(&repo, &rest),
        "move" => move_worktree(&repo, &parsed, &rest),
        "repair" => repair(&repo, &rest),
        other => Err(Error::Usage(format!(
            "error: unknown subcommand: `{other}'\n{USAGE}"
        ))),
    }
}

fn add(repo: &Repository, parsed: &ParsedArgs, args: &[&OsStr]) -> Result<()> {
    if args.is_empty() || args.len() > 2 {
        return Err(Error::Usage(
            "usage: git worktree add [<options>] <path> [<commit-ish>]\n".to_string(),
        ));
    }
    if parsed.value("reason").is_some() && !parsed.is_set("lock") {
        return Err(Error::fatal("--reason requires --lock"));
    }
    let new_branch = parsed.value("branch").is_some();
    let force_branch = parsed.value("force-branch").is_some();
    if new_branch && force_branch {
        return Err(Error::fatal(
            "options '-b' and '-B' cannot be used together",
        ));
    }
    if parsed.is_set("detach") && (new_branch || force_branch) {
        return Err(Error::fatal(
            "options '-b' and '--detach' cannot be used together",
        ));
    }
    if parsed.is_set("orphan")
        && (parsed.is_set("detach")
            || parsed.boolean("checkout") == Some(false)
            || parsed.boolean("track") == Some(true))
    {
        return Err(Error::fatal(
            "options '--orphan' and other options cannot be used together",
        ));
    }
    let path = absolute_worktree_path(args[0])?;
    if path.as_os_str().is_empty() || path.exists() && fs::read_dir(&path)?.next().is_some() {
        return Err(Error::fatal(format!("'{}' already exists", path.display())));
    }
    if path.exists() && !path.is_dir() {
        return Err(Error::fatal(format!(
            "'{}' is not a directory",
            path.display()
        )));
    }
    if registered_path(repo, &path)? && parsed.count("force") == 0 {
        return Err(Error::fatal(format!(
            "'{}' is already registered as a worktree",
            path.display()
        )));
    }
    let id = allocate_id(
        repo,
        path.file_name()
            .unwrap_or(OsStr::new("worktree"))
            .to_string_lossy()
            .as_ref(),
    );
    let admin = repo.common_dir.join("worktrees").join(&id);
    let linked_gitfile = path.join(".git");
    let mut branch = parsed
        .value("branch")
        .or_else(|| parsed.value("force-branch"))
        .map(|v| v.to_string_lossy().into_owned());
    let detached = parsed.is_set("detach");
    let orphan = parsed.is_set("orphan");
    if orphan && args.len() == 2 {
        return Err(Error::fatal(
            "options '--orphan' and a commit-ish cannot be used together",
        ));
    }
    let mut target = args.get(1).map(|v| v.to_string_lossy().into_owned());
    if target.as_deref() == Some("-") {
        target = previous_branch(repo).ok();
        if target.is_none() {
            return Err(Error::fatal("No branch to checkout"));
        }
    }
    if branch.is_none() && !detached && !orphan {
        if target.is_none() {
            branch = path.file_name().map(|s| s.to_string_lossy().into_owned());
        } else if let Some(name) = target.as_deref()
            && repo
                .read_ref_value(&format!("refs/heads/{name}"))?
                .is_some()
        {
            branch = Some(name.to_owned());
            target = None;
        }
    }
    let branch_name = branch.clone().unwrap_or_else(|| {
        path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    });
    let head_contents;
    if orphan {
        let name = branch.as_deref().unwrap_or(&branch_name);
        let refname = format!("refs/heads/{name}");
        if repo.read_ref_value(&refname)?.is_some() {
            return Err(Error::fatal(format!(
                "a branch named '{name}' already exists"
            )));
        }
        head_contents = format!("ref: {refname}\n").into_bytes();
    } else {
        let oid = if let Some(name) = target.as_deref() {
            repo.resolve_ref(name)
                .map_err(|_| Error::fatal(format!("invalid reference: {name}")))?
        } else {
            repo.resolve_ref("HEAD")?
        };
        if parsed.boolean("checkout") != Some(false)
            && repo
                .read_tree_entries(target.as_deref().unwrap_or("HEAD"))?
                .iter()
                .any(|entry| entry.mode & 0o170000 == 0o160000)
        {
            return Err(Error::fatal(
                "worktree add with submodules is not supported",
            ));
        }
        if let Some(name) = branch.as_deref() {
            let refname = format!("refs/heads/{name}");
            let current = repo.read_ref_value(&refname)?;
            if parsed.value("branch").is_some() && current.is_some() {
                return Err(Error::fatal(format!(
                    "a branch named '{name}' already exists"
                )));
            }
            if parsed.value("force-branch").is_none() && current.is_some() {
                return Err(Error::fatal(format!(
                    "a branch named '{name}' already exists"
                )));
            }
            if branch_is_checked_out(repo, &refname)? && parsed.count("force") == 0 {
                return Err(Error::fatal(format!(
                    "'{name}' is already checked out at another worktree"
                )));
            }
            let mut change = RefChange::update(&refname, RefValue::Oid(oid));
            change.expected = if parsed.value("force-branch").is_some() && current.is_some() {
                ExpectedValue::Any
            } else {
                ExpectedValue::Missing
            };
            repo.apply_ref_transaction(&[change], Some("worktree add"))?;
            head_contents = format!("ref: {refname}\n").into_bytes();
        } else if detached {
            head_contents = format!("{oid}\n").into_bytes();
        } else {
            // `worktree add <path>` creates the branch named after the path.
            let refname = format!("refs/heads/{branch_name}");
            let current = repo.read_ref_value(&refname)?;
            if let Some(RefValue::Oid(existing)) = current {
                if branch_is_checked_out(repo, &refname)? && parsed.count("force") == 0 {
                    return Err(Error::fatal(format!(
                        "'{branch_name}' is already checked out at another worktree"
                    )));
                }
                let resolved = existing;
                head_contents = format!("ref: {refname}\n").into_bytes();
                let _ = resolved;
            } else {
                repo.apply_ref_transaction(
                    &[RefChange {
                        expected: ExpectedValue::Missing,
                        ..RefChange::update(&refname, RefValue::Oid(oid))
                    }],
                    Some("worktree add"),
                )?;
                head_contents = format!("ref: {refname}\n").into_bytes();
                let _ = oid;
            }
            branch = Some(branch_name.clone());
        }
    }
    fs::create_dir_all(admin.join("info"))?;
    fs::create_dir_all(admin.join("refs"))?;
    fs::create_dir_all(&path)?;
    write_lockfile(&admin.join("HEAD"), &head_contents)?;
    write_lockfile(&admin.join("commondir"), b"../..\n")?;
    write_lockfile(
        &admin.join("gitdir"),
        format!("{}\n", linked_gitfile.display()).as_bytes(),
    )?;
    write_lockfile(
        &linked_gitfile,
        format!("gitdir: {}\n", admin.display()).as_bytes(),
    )?;
    let linked = Repository::open(admin.clone(), Some(path.clone()))?;
    if parsed.boolean("checkout") != Some(false) && !orphan {
        let entries = linked.read_tree_entries("HEAD")?;
        let mut index = linked.read_index()?;
        index.entries = entries;
        linked.write_index(&index)?;
        let symlinks = Config::read_all(Some(&linked))?
            .value("core.symlinks")
            .is_none_or(is_true);
        for entry in &index.entries {
            if entry.mode & 0o170000 == 0o160000 {
                continue;
            }
            let object = linked.read_object(&entry.oid)?;
            let content = linked.convert_worktree_content(
                &entry.path,
                &object.data,
                WorktreeConversion::Smudge,
            )?;
            checkout_blob(
                &worktree_path(&path, &entry.path),
                entry,
                &content,
                symlinks,
                true,
            )?;
        }
        for entry in &mut index.entries {
            if let Ok(meta) = fs::symlink_metadata(worktree_path(&path, &entry.path)) {
                apply_stat(entry, &meta);
            }
        }
        linked.write_index(&index)?;
    }
    if parsed.is_set("lock") {
        let reason = parsed
            .value("reason")
            .map(|v| v.to_string_lossy().into_owned())
            .unwrap_or_default();
        lock_admin(&admin, &reason)?;
    }
    if !parsed.is_set("quiet") {
        eprintln!(
            "Preparing worktree ({} {})",
            if detached {
                "detached HEAD"
            } else {
                "checking out"
            },
            branch.as_deref().unwrap_or("")
        );
        if let Ok(oid) = linked.resolve_ref("HEAD") {
            eprintln!("HEAD is now at {}", oid);
        }
    }
    Ok(())
}

fn list(repo: &Repository, parsed: &ParsedArgs) -> Result<()> {
    if parsed.is_set("null") && !parsed.is_set("porcelain") {
        return Err(Error::fatal("-z can only be used with --porcelain"));
    }
    if parsed.is_set("porcelain") && parsed.is_set("verbose") {
        return Err(Error::fatal(
            "options '--verbose' and '--porcelain' cannot be used together",
        ));
    }
    let mut records = Vec::new();
    if repo.worktree.is_some() || repo.is_bare() {
        let path = main_worktree_path(repo);
        records.push((path, repo.git_dir.clone(), repo.is_bare()));
    }
    let worktrees = repo.common_dir.join("worktrees");
    if worktrees.is_dir() {
        for entry in fs::read_dir(worktrees)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let admin = entry.path();
            let gitfile = fs::read_to_string(admin.join("gitdir")).unwrap_or_default();
            let marker = PathBuf::from(gitfile.trim());
            let path = marker.parent().unwrap_or(Path::new(".")).to_path_buf();
            records.push((path, admin, false));
        }
    }
    records.sort_by(|left, right| {
        let left_main = left.1 == repo.git_dir;
        let right_main = right.1 == repo.git_dir;
        right_main.cmp(&left_main).then(left.0.cmp(&right.0))
    });
    let max_path_len = records
        .iter()
        .map(|record| record.0.to_string_lossy().len())
        .max()
        .unwrap_or(0);
    let mut output = Vec::new();
    for (path, admin, bare) in records {
        let local = if admin == repo.git_dir {
            Repository::open(admin.clone(), (!bare).then_some(path.clone()))?
        } else {
            Repository::open(admin.clone(), Some(path.clone()))?
        };
        let head = local.read_ref_value("HEAD").ok().flatten();
        let (oid, branch) = match head {
            Some(RefValue::Oid(oid)) => (Some(oid), None),
            Some(RefValue::Symbolic(refname)) => (local.resolve_ref(&refname).ok(), Some(refname)),
            None => (None, None),
        };
        let short = oid
            .map(|id| id.to_hex()[..7.min(id.to_hex().len())].to_owned())
            .unwrap_or_else(|| "0000000".to_owned());
        let locked = fs::read_to_string(admin.join("locked")).ok();
        let prunable = !bare && !path.is_dir();
        let path_display = path.to_string_lossy().into_owned();
        if parsed.is_set("porcelain") {
            push_line(
                &mut output,
                format!("worktree {path_display}"),
                parsed.is_set("null"),
            );
            if bare {
                push_line(&mut output, "bare".to_owned(), parsed.is_set("null"));
            }
            if let Some(oid) = oid {
                push_line(&mut output, format!("HEAD {oid}"), parsed.is_set("null"));
            }
            if let Some(branch) = branch {
                push_line(
                    &mut output,
                    format!("branch {branch}"),
                    parsed.is_set("null"),
                );
            } else if !bare {
                push_line(&mut output, "detached".to_owned(), parsed.is_set("null"));
            }
            if let Some(reason) = locked {
                push_line(
                    &mut output,
                    if reason.is_empty() {
                        "locked".into()
                    } else {
                        format!("locked {}", quote_reason(&reason))
                    },
                    parsed.is_set("null"),
                );
            }
            if prunable {
                push_line(
                    &mut output,
                    "prunable gitdir file points to non-existent location".into(),
                    parsed.is_set("null"),
                );
            }
            push_line(&mut output, String::new(), parsed.is_set("null"));
        } else {
            let annotation = if bare {
                "(bare)".to_owned()
            } else if let Some(branch) = branch {
                format!(
                    "[{}]",
                    branch.strip_prefix("refs/heads/").unwrap_or(&branch)
                )
            } else {
                "(detached HEAD)".to_owned()
            };
            let padding = max_path_len.saturating_sub(path_display.len()) + 1;
            output.extend_from_slice(
                format!("{path_display}{}{short} {annotation}", " ".repeat(padding)).as_bytes(),
            );
            if locked.as_ref().is_some_and(|reason| reason.is_empty()) {
                output.extend_from_slice(b" locked");
            }
            if prunable {
                output.extend_from_slice(b" prunable");
            }
            output.push(b'\n');
            if parsed.is_set("verbose") {
                if let Some(reason) = locked.filter(|s| !s.is_empty()) {
                    output
                        .extend_from_slice(format!("\tlocked: {}\n", reason.trim_end()).as_bytes());
                }
                if prunable {
                    output.extend_from_slice(
                        b"\tprunable: gitdir file points to non-existent location\n",
                    );
                }
            }
        }
    }
    io::Write::write_all(&mut io::stdout().lock(), &output)?;
    Ok(())
}

fn remove(repo: &Repository, parsed: &ParsedArgs, args: &[&OsStr]) -> Result<()> {
    if args.len() != 1 {
        return Err(Error::Usage(
            "usage: git worktree remove [-f] <worktree>".into(),
        ));
    }
    let (path, admin) = find_worktree(repo, args[0])?;
    if admin == repo.git_dir {
        return Err(Error::fatal("main worktree cannot be removed"));
    }
    let locked = admin.join("locked");
    if locked.exists() && parsed.count("force") < 2 {
        return Err(Error::fatal("cannot remove a locked working tree"));
    }
    let linked = Repository::open(admin.clone(), Some(path.clone()))?;
    let dirty = linked
        .status_snapshot("all", false)?
        .items
        .iter()
        .any(|item| item.index_status != ' ' || item.worktree_status != ' ' || item.untracked);
    let has_submodules = linked
        .read_index()?
        .entries
        .iter()
        .any(|entry| entry.mode & 0o170000 == 0o160000);
    if (dirty || has_submodules) && parsed.count("force") == 0 {
        return Err(Error::fatal(
            "worktree contains modified or untracked files, use --force to delete it",
        ));
    }
    if path.exists() {
        fs::remove_dir_all(&path)?;
    }
    fs::remove_dir_all(admin)?;
    Ok(())
}

fn prune(repo: &Repository, parsed: &ParsedArgs) -> Result<()> {
    let root = repo.common_dir.join("worktrees");
    if !root.is_dir() {
        return Ok(());
    }
    let mut messages = Vec::new();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let admin = entry.path();
        if admin.join("locked").exists() {
            continue;
        }
        let gitdir = fs::read_to_string(admin.join("gitdir")).unwrap_or_default();
        let path = PathBuf::from(gitdir.trim())
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        if !path.exists() {
            if parsed.is_set("dry-run") {
                messages.push(format!(
                    "Would remove worktrees/{}",
                    entry.file_name().to_string_lossy()
                ));
            } else {
                fs::remove_dir_all(&admin)?;
                messages.push(format!(
                    "Removing worktrees/{}",
                    entry.file_name().to_string_lossy()
                ));
            }
        }
    }
    if parsed.is_set("verbose") {
        for message in messages {
            eprintln!("{message}");
        }
    }
    Ok(())
}

fn lock(repo: &Repository, parsed: &ParsedArgs, args: &[&OsStr]) -> Result<()> {
    if args.len() != 1 {
        return Err(Error::Usage(
            "usage: git worktree lock [--reason <string>] <worktree>".into(),
        ));
    }
    let (_, admin) = find_worktree(repo, args[0])?;
    let reason = parsed
        .value("reason")
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_default();
    lock_admin(&admin, &reason)
}

fn unlock(repo: &Repository, args: &[&OsStr]) -> Result<()> {
    if args.len() != 1 {
        return Err(Error::Usage("usage: git worktree unlock <worktree>".into()));
    }
    let (_, admin) = find_worktree(repo, args[0])?;
    fs::remove_file(admin.join("locked")).map_err(|_| Error::fatal("not locked"))
}

fn move_worktree(repo: &Repository, parsed: &ParsedArgs, args: &[&OsStr]) -> Result<()> {
    if args.len() != 2 {
        return Err(Error::Usage(
            "usage: git worktree move <worktree> <new-path>".into(),
        ));
    }
    let (old, admin) = find_worktree(repo, args[0])?;
    if admin == repo.git_dir {
        return Err(Error::fatal("cannot move the main working tree"));
    }
    if admin.join("locked").exists() && parsed.count("force") < 2 {
        return Err(Error::fatal("cannot move a locked working tree"));
    }
    let index = Repository::open(admin.clone(), Some(old.clone()))?.read_index()?;
    if index
        .entries
        .iter()
        .any(|entry| entry.mode & 0o170000 == 0o160000)
    {
        return Err(Error::fatal(
            "working trees containing submodules cannot be moved",
        ));
    }
    let new = absolute_worktree_path(args[1])?;
    if new.exists() {
        return Err(Error::fatal("destination path already exists"));
    }
    if let Some(parent) = new.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(&old, &new)?;
    write_lockfile(
        &admin.join("gitdir"),
        format!("{}\n", new.join(".git").display()).as_bytes(),
    )?;
    write_lockfile(
        &new.join(".git"),
        format!("gitdir: {}\n", admin.display()).as_bytes(),
    )
}

fn repair(repo: &Repository, args: &[&OsStr]) -> Result<()> {
    if args.is_empty() {
        // Repair the link from the current linked worktree back to its admin dir.
        if repo.git_dir != repo.common_dir
            && let Some(root) = repo.worktree.as_deref()
        {
            write_lockfile(
                &repo.git_dir.join("gitdir"),
                format!("{}\n", root.join(".git").display()).as_bytes(),
            )?;
        }
        let worktrees = repo.common_dir.join("worktrees");
        if worktrees.is_dir() {
            for entry in fs::read_dir(worktrees)? {
                let admin = entry?.path();
                if let Ok(gitdir) = fs::read_to_string(admin.join("gitdir")) {
                    let marker = PathBuf::from(gitdir.trim());
                    if marker.exists() {
                        write_lockfile(
                            &marker,
                            format!("gitdir: {}\n", admin.display()).as_bytes(),
                        )?;
                    }
                }
            }
        }
        return Ok(());
    }
    for arg in args {
        let path = absolute_worktree_path(arg)?;
        let marker = path.join(".git");
        let contents = fs::read_to_string(&marker)?;
        let gitdir = contents
            .trim()
            .strip_prefix("gitdir:")
            .ok_or("invalid .git file")?
            .trim();
        let admin = absolute_path(&path, Path::new(gitdir));
        write_lockfile(
            &admin.join("gitdir"),
            format!("{}\n", marker.display()).as_bytes(),
        )?;
        write_lockfile(&marker, format!("gitdir: {}\n", admin.display()).as_bytes())?;
    }
    Ok(())
}

fn lock_admin(admin: &Path, reason: &str) -> Result<()> {
    if admin.join("locked").exists() {
        return Err(Error::fatal("already locked"));
    }
    write_lockfile(&admin.join("locked"), format!("{reason}\n").as_bytes())
}

fn find_worktree(repo: &Repository, name: &OsStr) -> Result<(PathBuf, PathBuf)> {
    let requested = absolute_worktree_path(name).ok();
    let needle = name.to_string_lossy();
    let root = repo.common_dir.join("worktrees");
    if root.is_dir() {
        for entry in fs::read_dir(root)? {
            let admin = entry?.path();
            if !admin.is_dir() {
                continue;
            }
            let text = fs::read_to_string(admin.join("gitdir")).unwrap_or_default();
            let path = PathBuf::from(text.trim())
                .parent()
                .unwrap_or(Path::new("."))
                .to_path_buf();
            let id = admin.file_name().unwrap_or_default().to_string_lossy();
            if requested.as_ref().is_some_and(|p| *p == path)
                || needle == id
                || path.ends_with(name)
            {
                return Ok((path, admin));
            }
        }
    }
    Err(Error::fatal(format!("'{}' is not a working tree", needle)))
}

fn absolute_worktree_path(path: &OsStr) -> Result<PathBuf> {
    let path = Path::new(path);
    let cwd = env::current_dir()?;
    let absolute = absolute_path(&cwd, path);
    if let Some(parent) = absolute.parent() {
        let parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
        Ok(parent.join(absolute.file_name().unwrap_or_default()))
    } else {
        Ok(absolute)
    }
}

fn registered_path(repo: &Repository, path: &Path) -> Result<bool> {
    let root = repo.common_dir.join("worktrees");
    if !root.is_dir() {
        return Ok(false);
    }
    for entry in fs::read_dir(root)? {
        let admin = entry?.path();
        let marker = fs::read_to_string(admin.join("gitdir")).unwrap_or_default();
        if PathBuf::from(marker.trim()).parent() == Some(path) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn allocate_id(repo: &Repository, base: &str) -> String {
    let root = repo.common_dir.join("worktrees");
    let clean = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect::<String>();
    let mut id = clean.clone();
    let mut suffix = 1;
    while root.join(&id).exists() {
        id = format!("{clean}{suffix}");
        suffix += 1;
    }
    id
}

fn branch_is_checked_out(repo: &Repository, refname: &str) -> Result<bool> {
    if repo.worktree.is_some()
        && matches!(repo.read_ref_value("HEAD")?, Some(RefValue::Symbolic(ref current)) if current == refname)
    {
        return Ok(true);
    }
    let root = repo.common_dir.join("worktrees");
    if !root.is_dir() {
        return Ok(false);
    }
    for entry in fs::read_dir(root)? {
        let admin = entry?.path();
        let head = fs::read_to_string(admin.join("HEAD")).unwrap_or_default();
        if head.trim() == format!("ref: {refname}") {
            return Ok(true);
        }
    }
    Ok(false)
}

fn previous_branch(repo: &Repository) -> Result<String> {
    let config = Config::read_all(Some(repo))?;
    config
        .value("core.logAllRefUpdates")
        .map(str::to_owned)
        .ok_or_else(|| Error::fatal("No branch to checkout"))
}

fn main_worktree_path(repo: &Repository) -> PathBuf {
    if let Some(path) = &repo.worktree {
        return path.clone();
    }
    repo.common_dir.clone()
}

fn push_line(out: &mut Vec<u8>, line: String, nul: bool) {
    out.extend_from_slice(line.as_bytes());
    out.push(if nul { 0 } else { b'\n' });
}

fn quote_reason(reason: &str) -> String {
    let reason = reason.trim_end();
    if reason.contains(['\n', '\r', '\t', '"', '\\']) {
        format!(
            "\"{}\"",
            reason
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n")
                .replace('\r', "\\r")
                .replace('\t', "\\t")
        )
    } else {
        reason.to_owned()
    }
}
