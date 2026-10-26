use std::fs;

use ori_core::config::Config;
use ori_core::object::ObjectKind;
use ori_core::refs::{ExpectedValue, RefChange, RefValue, valid_refname};
use ori_core::repo::Repository;
use ori_core::wildmatch::wildmatch_str;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs};
use super::plumbing::resolve_object_name;

pub(super) const USAGE: &str = "usage: git branch [<options>] [-r | -a] [--list] [<pattern>...]\n       git branch [-f] <branch-name> [<start-point>]\n       git branch (-m|-M) [<old-branch>] <new-branch>\n       git branch (-d|-D) <branch-name>...\n";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help"),
    Opt::boolean(Some('d'), "delete", true, "delete fully merged branch"),
    Opt::new(
        Some('D'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "delete branch even if not merged",
    ),
    Opt::boolean(Some('f'), "force", true, "force create, move or delete"),
    Opt::boolean(
        Some('m'),
        "move",
        true,
        "move/rename a branch and its reflog",
    ),
    Opt::new(
        Some('M'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "move/rename a branch, even if the new name exists",
    ),
    Opt::boolean(Some('l'), "list", true, "list branches"),
    Opt::boolean(
        Some('a'),
        "all",
        true,
        "list both remote-tracking and local branches",
    ),
    Opt::boolean(
        Some('r'),
        "remotes",
        true,
        "list or delete (if used with -d) the remote-tracking branches",
    ),
    Opt::count(
        Some('v'),
        "verbose",
        true,
        "show hash and subject, provide twice to show in-place edits",
    ),
    Opt::boolean(Some('q'), "quiet", true, "suppress informational messages"),
    Opt::optional(
        None,
        "track",
        "direct|inherit",
        false,
        "set up tracking mode for the new branch",
    ),
    Opt::boolean(
        None,
        "no-track",
        false,
        "do not set up tracking configuration",
    ),
    Opt::boolean(None, "show-current", false, "show the current branch name"),
    Opt::string_list(None, "sort", "key", false, "field name to sort on"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(USAGE.to_owned()));
    }
    if parsed.is_set("show-current") {
        let repo = Repository::discover()?;
        if let Some(name) = current_branch(&repo)? {
            println!("{name}");
        }
        return Ok(());
    }
    // `-D` and `-M` are short-only parse-options entries; their canonical names are the letters.
    let delete = parsed.is_set("delete") || parsed.is_set("D");
    let move_branch = parsed.is_set("move") || parsed.is_set("M");
    let force = parsed.is_set("force") || parsed.is_set("D") || parsed.is_set("M");
    let list = parsed.is_set("list")
        || parsed.is_set("all")
        || parsed.is_set("remotes")
        || parsed.count("verbose") > 0;
    let all = parsed.is_set("all");
    let remotes = parsed.is_set("remotes");
    let verbose = parsed.count("verbose");
    let quiet = parsed.is_set("quiet");
    let _sort_keys = parsed.values("sort");
    let positional = parsed
        .arguments
        .iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let repo = Repository::discover()?;
    if move_branch {
        return rename(&repo, &positional, force, quiet);
    }
    if delete {
        return delete_branches(&repo, &positional, force, quiet, remotes);
    }
    if list || positional.is_empty() {
        return list_branches(&repo, all, remotes, verbose, &positional);
    }
    if positional.len() > 2 {
        return Err(usage("too many arguments"));
    }
    let name = &positional[0];
    if name == "HEAD" || !valid_refname(&format!("refs/heads/{name}"), false, false) {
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
    let oid = resolve_object_name(&repo, start).or_else(|error| {
        let Some((remote, branch)) = start.split_once('/') else {
            return Err(error);
        };
        repo.resolve_ref(&format!("refs/remotes/{remote}/{branch}"))
            .map_err(|_| error)
    })?;
    let object = repo.read_object(&oid)?;
    if object.kind != ObjectKind::Commit {
        return Err(Error::fatal(format!("not a valid object name: '{start}'")));
    }
    let track_mode = parsed.value("track").and_then(|value| value.to_str());
    let tracking = branch_tracking_configuration(
        &repo,
        name,
        start,
        parsed.is_set("track"),
        track_mode,
        parsed.is_set("no-track"),
    )?;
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
    if let Some((remote, merges, label)) = tracking {
        write_branch_tracking(&repo, name, &remote, &merges)?;
        if !quiet {
            println!("branch '{name}' set up to track '{label}'.");
        }
    }
    let _ = quiet;
    Ok(())
}

pub(super) fn branch_tracking_configuration(
    repo: &Repository,
    new_branch: &str,
    start: &str,
    explicit: bool,
    requested_mode: Option<&str>,
    no_track: bool,
) -> Result<Option<(String, Vec<String>, String)>> {
    if no_track {
        return Ok(None);
    }
    let config = Config::read_all(Some(repo))?;
    let auto_mode = config.value("branch.autoSetupMerge").unwrap_or("true");
    let mode = requested_mode.unwrap_or(auto_mode);
    let is_remote_start = remote_tracking_start(repo, &config, start)?.is_some();
    let should_track = explicit
        || (auto_mode != "false"
            && (is_remote_start || auto_mode == "always" || auto_mode == "inherit"));
    if !should_track {
        return Ok(None);
    }
    if mode == "inherit" {
        let source = start
            .strip_prefix("refs/heads/")
            .map(str::to_owned)
            .or_else(|| {
                repo.ref_exists(&format!("refs/heads/{start}"))
                    .ok()
                    .filter(|exists| *exists)
                    .map(|_| start.to_owned())
            })
            .or_else(|| {
                (start == "HEAD")
                    .then(|| current_branch(repo).ok().flatten())
                    .flatten()
            })
            .ok_or_else(|| Error::fatal("cannot inherit tracking information from a non-branch"))?;
        let remote = config
            .value(&format!("branch.{source}.remote"))
            .ok_or_else(|| Error::fatal(format!("branch '{source}' has no upstream information")))?
            .to_owned();
        let merges = config_values(&config, &format!("branch.{source}.merge"));
        if merges.is_empty() {
            return Err(Error::fatal(format!(
                "branch '{source}' has no upstream information"
            )));
        }
        let first_merge = merges
            .first()
            .map(|merge| merge.strip_prefix("refs/heads/").unwrap_or(merge))
            .unwrap_or(&source);
        let label = if remote == "." {
            first_merge.to_owned()
        } else {
            format!("{remote}/{first_merge}")
        };
        return Ok(Some((remote, merges, label)));
    }
    if let Some((remote, branch, tracking)) = remote_tracking_start(repo, &config, start)? {
        if mode == "simple" && new_branch != branch {
            return Ok(None);
        }
        let remote_config = ori_core::transport::RemoteConfig::from_config(&config, &remote)?;
        let source = format!("refs/heads/{branch}");
        if !remote_config.fetch.iter().any(|spec| {
            !spec.negative && spec.map_source(&source).as_deref() == Some(tracking.as_str())
        }) {
            if explicit {
                return Err(Error::fatal(format!(
                    "cannot set up tracking information; starting point '{start}' is not fetched from remote '{remote}'"
                )));
            }
            return Ok(None);
        }
        let label = format!("{remote}/{branch}");
        return Ok(Some((remote, vec![source], label)));
    }
    let local_branch = start
        .strip_prefix("refs/heads/")
        .map(str::to_owned)
        .or_else(|| {
            repo.ref_exists(&format!("refs/heads/{start}"))
                .ok()
                .filter(|exists| *exists)
                .map(|_| start.to_owned())
        })
        .or_else(|| {
            (start == "HEAD")
                .then(|| current_branch(repo).ok().flatten())
                .flatten()
        });
    if let Some(branch) = local_branch
        && (explicit || auto_mode == "always")
    {
        return Ok(Some((
            ".".to_owned(),
            vec![format!("refs/heads/{branch}")],
            branch,
        )));
    }
    if explicit {
        return Err(Error::fatal(format!(
            "cannot set up tracking information; starting point '{start}' is not a branch"
        )));
    }
    Ok(None)
}

fn remote_tracking_start(
    repo: &Repository,
    config: &Config,
    start: &str,
) -> Result<Option<(String, String, String)>> {
    let tracking = if let Some(tail) = start.strip_prefix("refs/remotes/") {
        tail.to_owned()
    } else if let Some((remote, branch)) = start.split_once('/') {
        let candidate = format!("{remote}/{branch}");
        if !repo.ref_exists(&format!("refs/remotes/{candidate}"))? {
            return Ok(None);
        }
        candidate
    } else {
        return Ok(None);
    };
    let Some((remote, branch)) = tracking.split_once('/') else {
        return Ok(None);
    };
    let remote_config = ori_core::transport::RemoteConfig::from_config(config, remote)?;
    Ok(remote_config
        .fetch
        .iter()
        .any(|spec| {
            !spec.negative
                && spec.map_source(&format!("refs/heads/{branch}")).as_deref()
                    == Some(format!("refs/remotes/{tracking}").as_str())
        })
        .then(|| {
            (
                remote.to_owned(),
                branch.to_owned(),
                format!("refs/remotes/{tracking}"),
            )
        }))
}

pub(super) fn write_branch_tracking(
    repo: &Repository,
    branch: &str,
    remote: &str,
    merges: &[String],
) -> Result<()> {
    let mut config = Config::read_all(Some(repo))?;
    config.push_pair(
        &format!("branch.{branch}.remote"),
        Some(remote.to_owned()),
        "config",
        "local",
    )?;
    for merge in merges {
        config.push_pair(
            &format!("branch.{branch}.merge"),
            Some(merge.clone()),
            "config",
            "local",
        )?;
    }
    super::transport_commands::rewrite_local_config(repo, &config)
}

fn config_values(config: &Config, key: &str) -> Vec<String> {
    config
        .get_all(key)
        .into_iter()
        .filter_map(|entry| entry.value.clone())
        .collect()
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
fn delete_branches(
    repo: &Repository,
    names: &[String],
    force: bool,
    quiet: bool,
    remotes: bool,
) -> Result<()> {
    if names.is_empty() {
        return Err(usage("branch name required"));
    }
    let current = current_branch(repo)?;
    for name in names {
        let refname = if name.starts_with("refs/") {
            name.clone()
        } else if remotes {
            format!("refs/remotes/{name}")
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
        if !force
            && !remotes
            && let Some(head) = repo.read_ref_value("HEAD")?
        {
            let head_oid = match head {
                RefValue::Oid(id) => Some(id),
                RefValue::Symbolic(target) => repo.read_ref_value(&target)?.and_then(|v| match v {
                    RefValue::Oid(id) => Some(id),
                    _ => None,
                }),
            };
            let merge_base = head_oid.or_else(|| {
                let config = Config::read_all(Some(repo)).ok()?;
                let remote = config.value(&format!("branch.{name}.remote"))?;
                let merge = config.value(&format!("branch.{name}.merge"))?;
                let target = if remote == "." {
                    merge.to_owned()
                } else {
                    format!(
                        "refs/remotes/{remote}/{}",
                        merge.strip_prefix("refs/heads/").unwrap_or(merge)
                    )
                };
                repo.resolve_ref(&target).ok()
            });
            let merged = merge_base.is_some_and(|base| {
                ori_core::revision::reachable_commits(repo, &[base], false)
                    .is_ok_and(|reachable| reachable.contains_key(&oid))
            });
            if !merged {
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
        if !remotes {
            let mut config = Config::read_all(Some(repo))?;
            config.entries.retain(|entry| {
                !entry.section.eq_ignore_ascii_case("branch")
                    || entry.subsection.as_deref() != Some(name)
            });
            super::transport_commands::rewrite_local_config(repo, &config)?;
        }
        if !quiet {
            if remotes {
                println!(
                    "Deleted remote-tracking branch {name} (was {}).",
                    oid.to_string().chars().take(7).collect::<String>()
                );
            } else {
                println!(
                    "Deleted branch {name} (was {}).",
                    oid.to_string().chars().take(7).collect::<String>()
                );
            }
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
