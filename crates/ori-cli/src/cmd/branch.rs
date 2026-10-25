use std::ffi::OsString;
use std::fs;

use ori_core::config::Config;
use ori_core::object::ObjectKind;
use ori_core::refs::{ExpectedValue, RefChange, RefValue, valid_refname};
use ori_core::repo::Repository;
use ori_core::wildmatch::wildmatch_str;
use ori_core::{Error, Result};

use super::plumbing::resolve_object_name;

pub fn run(args: &[OsString]) -> Result<()> {
    let mut delete = false;
    let mut force = false;
    let mut move_branch = false;
    let mut list = false;
    let mut all = false;
    let mut remotes = false;
    let mut verbose = 0;
    let mut quiet = false;
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].to_string_lossy();
        match arg.as_ref() {
            "-d" | "--delete" => delete = true,
            "-D" => { delete = true; force = true; },
            "-f" | "--force" => force = true,
            "-m" | "--move" => move_branch = true,
            "-M" => { move_branch = true; force = true; },
            "-l" | "--list" => list = true,
            "-a" | "--all" => { all = true; list = true; },
            "-r" | "--remotes" => { remotes = true; list = true; },
            "-v" | "--verbose" => { verbose += 1; list = true; },
            "-q" | "--quiet" => quiet = true,
            "--show-current" => { let repo = Repository::discover()?; if let Some(name) = current_branch(&repo)? { println!("{name}"); } return Ok(()); },
            "--help" | "-h" => return Err(Error::UsageHelp("usage: git branch [<options>] [-r | -a] [--list] [<pattern>...]\n       git branch [-f] <branch-name> [<start-point>]\n       git branch (-m|-M) [<old-branch>] <new-branch>\n       git branch (-d|-D) <branch-name>...\n".into())),
            "--" => { positional.extend(args[i+1..].iter().map(|v| v.to_string_lossy().into_owned())); break; }
            _ if arg.starts_with("--sort=") => (),
            _ if arg.starts_with('-') && arg.chars().skip(1).all(|c| c == 'v') => { verbose += arg.len()-1; list = true; },
            _ if arg.starts_with('-') => return Err(usage(format!("unknown option `{arg}'"))),
            _ => positional.push(arg.into_owned()),
        }
        i += 1;
    }
    let repo = Repository::discover()?;
    if move_branch {
        return rename(&repo, &positional, force, quiet);
    }
    if delete {
        return delete_branches(&repo, &positional, force, quiet);
    }
    if list || positional.is_empty() {
        return list_branches(&repo, all, remotes, verbose, &positional);
    }
    if positional.len() > 2 {
        return Err(usage("too many arguments"));
    }
    let name = &positional[0];
    if !valid_refname(&format!("refs/heads/{name}"), false, false) {
        return Err(Error::fatal(format!("'{name}' is not a valid branch name")));
    }
    let refname = format!("refs/heads/{name}");
    let exists = repo.ref_exists(&refname)?;
    if exists && !force {
        return Err(Error::fatal(format!(
            "a branch named '{name}' already exists"
        )));
    }
    let start = positional.get(1).map(String::as_str).unwrap_or("HEAD");
    let oid = resolve_object_name(&repo, start)?;
    let object = repo.read_object(&oid)?;
    if object.kind != ObjectKind::Commit {
        return Err(Error::fatal(format!("not a valid object name: '{start}'")));
    }
    let change = RefChange {
        name: refname,
        new_value: Some(RefValue::Oid(oid)),
        expected: if exists {
            ExpectedValue::Any
        } else {
            ExpectedValue::Missing
        },
        verify_only: false,
        no_deref: true,
        create_reflog: true,
    };
    repo.apply_ref_transaction(&[change], Some(&format!("branch: Created from {start}")))?;
    let _ = quiet;
    Ok(())
}

fn current_branch(repo: &Repository) -> Result<Option<String>> {
    match repo.read_ref_value("HEAD")? {
        Some(RefValue::Symbolic(target)) => {
            Ok(target.strip_prefix("refs/heads/").map(str::to_owned))
        }
        _ => Ok(None),
    }
}
fn list_branches(
    repo: &Repository,
    all: bool,
    remotes: bool,
    verbose: usize,
    patterns: &[String],
) -> Result<()> {
    let current = current_branch(repo)?;
    let config = Config::read_all(Some(repo))?;
    if let Some(value) = config.value("branch.autoSetupRebase")
        && !matches!(value, "never" | "local" | "remote" | "always")
    {
        return Err(Error::fatal(format!(
            "malformed value for branch.autoSetupRebase: {value}"
        )));
    }
    let abbrev = config
        .value("core.abbrev")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(7)
        .max(4);
    let mut names = repo
        .enumerate_refs()?
        .into_iter()
        .filter_map(|(name, oid)| {
            let short = if let Some(v) = name.strip_prefix("refs/heads/") {
                if remotes {
                    return None;
                }
                v
            } else {
                let v = name.strip_prefix("refs/remotes/")?;
                if !all && !remotes {
                    return None;
                }
                v
            };
            if !patterns.is_empty()
                && !patterns
                    .iter()
                    .any(|p| wildmatch_str(p, short, 0) || short.starts_with(&format!("{p}/")))
            {
                return None;
            }
            Some((short.to_owned(), oid))
        })
        .collect::<Vec<_>>();
    names.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, oid) in names {
        let marker = if current.as_deref() == Some(&name) {
            '*'
        } else {
            ' '
        };
        if verbose > 0 {
            let mut oid_text = oid.to_string();
            oid_text.truncate(abbrev.min(oid_text.len()));
            let subject = repo
                .read_object(&oid)
                .ok()
                .filter(|o| o.kind == ObjectKind::Commit)
                .map(|o| commit_subject(&o.data))
                .unwrap_or_default();
            println!(
                "{marker} {name} {}{oid_text} {subject}",
                if marker == '*' { " " } else { "" }
            );
        } else {
            println!("{marker} {name}");
        }
    }
    Ok(())
}
pub(super) fn commit_subject(data: &[u8]) -> String {
    let body = data
        .windows(2)
        .position(|w| w == b"\n\n")
        .map(|p| &data[p + 2..])
        .unwrap_or(&[]);
    String::from_utf8_lossy(body)
        .trim_start_matches('\n')
        .lines()
        .next()
        .unwrap_or("")
        .to_owned()
}
fn delete_branches(repo: &Repository, names: &[String], force: bool, quiet: bool) -> Result<()> {
    if names.is_empty() {
        return Err(usage("branch name required"));
    }
    let current = current_branch(repo)?;
    for name in names {
        let refname = if name.starts_with("refs/") {
            name.clone()
        } else {
            format!("refs/heads/{name}")
        };
        if current
            .as_deref()
            .is_some_and(|c| refname == format!("refs/heads/{c}"))
        {
            return Err(Error::fatal(format!(
                "Cannot delete branch '{name}' checked out at '{}'",
                repo.worktree.as_deref().unwrap_or(&repo.git_dir).display()
            )));
        }
        let Some(RefValue::Oid(oid)) = repo.read_ref_value(&refname)? else {
            return Err(Error::fatal(format!("branch '{name}' not found")));
        };
        if !force && let Some(head) = repo.read_ref_value("HEAD")? {
            let head_oid = match head {
                RefValue::Oid(id) => Some(id),
                RefValue::Symbolic(target) => repo.read_ref_value(&target)?.and_then(|v| match v {
                    RefValue::Oid(id) => Some(id),
                    _ => None,
                }),
            };
            if head_oid != Some(oid) {
                return Err(Error::fatal(format!(
                    "The branch '{name}' is not fully merged."
                )));
            }
        }
        repo.apply_ref_transaction(
            &[RefChange {
                name: refname.clone(),
                new_value: None,
                expected: ExpectedValue::Oid(oid),
                verify_only: false,
                no_deref: true,
                create_reflog: false,
            }],
            Some("branch: Deleted"),
        )?;
        let _ = fs::remove_file(repo.common_dir.join("logs").join(&refname));
        if !quiet {
            println!(
                "Deleted branch {name} (was {}).",
                oid.to_string().chars().take(7).collect::<String>()
            );
        }
    }
    Ok(())
}
fn rename(repo: &Repository, args: &[String], force: bool, quiet: bool) -> Result<()> {
    if args.is_empty() || args.len() > 2 {
        return Err(usage("branch -m requires a new branch name"));
    }
    let current = current_branch(repo)?;
    let (old, new) = if args.len() == 1 {
        (
            current.clone().ok_or_else(|| {
                Error::fatal("cannot rename the current branch while not on a branch")
            })?,
            args[0].clone(),
        )
    } else {
        (args[0].clone(), args[1].clone())
    };
    if !valid_refname(&format!("refs/heads/{new}"), false, false) {
        return Err(Error::fatal(format!("'{new}' is not a valid branch name")));
    }
    let old_ref = format!("refs/heads/{old}");
    let new_ref = format!("refs/heads/{new}");
    let old_value = repo.read_ref_value(&old_ref)?;
    let new_exists = repo.ref_exists(&new_ref)?;
    if old_value.is_none() && current.as_deref() == Some(&old) {
        if new_exists && !force {
            return Err(Error::fatal(format!("branch '{new}' already exists")));
        }
        repo.apply_ref_transaction(
            &[RefChange {
                name: "HEAD".into(),
                new_value: Some(RefValue::Symbolic(new_ref)),
                expected: ExpectedValue::Symbolic(old_ref),
                verify_only: false,
                no_deref: true,
                create_reflog: false,
            }],
            Some("Branch: renamed"),
        )?;
        return Ok(());
    }
    let Some(RefValue::Oid(oid)) = old_value else {
        return Err(Error::fatal(format!("branch '{old}' not found")));
    };
    if new_exists && !force {
        return Err(Error::fatal(format!("branch '{new}' already exists")));
    }
    let mut changes = vec![
        RefChange {
            name: old_ref.clone(),
            new_value: None,
            expected: ExpectedValue::Oid(oid),
            verify_only: false,
            no_deref: true,
            create_reflog: false,
        },
        RefChange {
            name: new_ref.clone(),
            new_value: Some(RefValue::Oid(oid)),
            expected: if new_exists {
                ExpectedValue::Any
            } else {
                ExpectedValue::Missing
            },
            verify_only: false,
            no_deref: true,
            create_reflog: true,
        },
    ];
    if current.as_deref() == Some(&old) {
        changes.push(RefChange {
            name: "HEAD".into(),
            new_value: Some(RefValue::Symbolic(new_ref.clone())),
            expected: ExpectedValue::Symbolic(old_ref.clone()),
            verify_only: false,
            no_deref: true,
            create_reflog: false,
        });
    }
    if new_exists && let Some(RefValue::Oid(existing)) = repo.read_ref_value(&new_ref)? {
        changes[1].expected = ExpectedValue::Oid(existing);
    }
    repo.apply_ref_transaction(&changes, Some("Branch: renamed"))?;
    move_reflog(repo, &old, &new)?;
    if !quiet {
        println!("Branch '{old}' renamed to '{new}'.");
    }
    Ok(())
}
fn move_reflog(repo: &Repository, old: &str, new: &str) -> Result<()> {
    let old_path = repo.common_dir.join("logs/refs/heads").join(old);
    let new_path = repo.common_dir.join("logs/refs/heads").join(new);
    if old_path.exists() {
        if let Some(parent) = new_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(old_path, new_path)?;
    }
    Ok(())
}
fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!(
        "error: {}\nusage: git branch [<options>] [<branchname> [<start-point>]]",
        message.into()
    ))
}
