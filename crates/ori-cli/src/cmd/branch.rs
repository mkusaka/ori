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
    Opt::string(None, "format", "format", true, "format the output"),
    Opt::boolean(None, "omit-empty", false, "omit empty formatted refs"),
    Opt::boolean(
        Some('i'),
        "ignore-case",
        false,
        "sorting and filtering are case insensitive",
    ),
    Opt::string(
        None,
        "points-at",
        "object",
        false,
        "list branches pointing at object",
    ),
    Opt::integer(
        None,
        "abbrev",
        "n",
        false,
        "use at least <n> hexadecimal digits",
    ),
    Opt::boolean(None, "no-abbrev", false, "show full object names"),
    Opt::optional(None, "merged", "commit", false, "list merged branches"),
    Opt::optional(None, "no-merged", "commit", false, "list unmerged branches"),
    Opt::optional(
        None,
        "contains",
        "commit",
        false,
        "list branches containing commit",
    ),
    Opt::optional(
        None,
        "no-contains",
        "commit",
        false,
        "list branches not containing commit",
    ),
    Opt::optional(None, "column", "options", true, "list branches in columns"),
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
        || parsed.count("verbose") > 0
        || parsed.value("format").is_some()
        || parsed.value("points-at").is_some()
        || ["merged", "no-merged", "contains", "no-contains"]
            .iter()
            .any(|name| parsed.boolean(name).is_some());
    let all = parsed.is_set("all");
    let remotes = parsed.is_set("remotes");
    let verbose = parsed.count("verbose");
    if parsed.is_set("column") && verbose > 0 {
        return Err(usage("--column and --verbose are incompatible"));
    }
    let quiet = parsed.is_set("quiet");
    let _sort_keys = parsed.values("sort");
    let positional = parsed
        .arguments
        .iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let repo = Repository::discover()?;
    if (move_branch || delete)
        && ["merged", "no-merged", "contains", "no-contains"]
            .iter()
            .any(|name| parsed.boolean(name).is_some())
    {
        return Err(usage(
            "reachability filters are incompatible with branch modification",
        ));
    }
    if move_branch {
        return rename(&repo, &positional, force, quiet);
    }
    if delete {
        return delete_branches(&repo, &positional, force, quiet, remotes);
    }
    if list || positional.is_empty() {
        return list_branches(&repo, all, remotes, verbose, &positional, &parsed);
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
    if explicit
        && (start.starts_with("refs/tags/")
            || (!start.starts_with("refs/heads/")
                && repo.ref_exists(&format!("refs/tags/{start}"))?))
    {
        return Err(Error::fatal(format!(
            "cannot set up tracking information; starting point '{start}' is not a branch"
        )));
    }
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
    parsed: &ParsedArgs,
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
    let abbrev = if parsed.is_set("no-abbrev") {
        repo.hash.size() * 2
    } else {
        parsed
            .integer("abbrev")
            .map(|value| value.max(0) as usize)
            .or_else(|| {
                config
                    .value("core.abbrev")
                    .and_then(|v| v.parse::<usize>().ok())
            })
            .unwrap_or(7)
            .max(4)
    };
    let mut filter_args = parsed.clone();
    let mut patterns = patterns.to_vec();
    for filter in ["merged", "no-merged", "contains", "no-contains"] {
        while let Some(candidate) = patterns.first() {
            let Some(option_index) = filter_args
                .options
                .iter()
                .position(|option| option.name == filter && option.value.is_none())
            else {
                break;
            };
            if ori_core::revision::resolve_commit(repo, candidate).is_err() {
                if resolve_object_name(repo, candidate).is_ok() {
                    return Err(Error::fatal(format!("'{candidate}' is not a commit")));
                }
                break;
            }
            filter_args.options[option_index].value = Some(candidate.into());
            patterns.remove(0);
        }
    }
    let ignore_case = parsed.is_set("ignore-case");
    let mut sort_keys = parsed
        .values("sort")
        .into_iter()
        .map(|v| v.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    if sort_keys.is_empty() {
        sort_keys = config
            .get_all("branch.sort")
            .into_iter()
            .map(|entry| entry.value_or_true().to_owned())
            .collect();
    }
    for key in &sort_keys {
        super::for_each_ref::validate_sort_spec(key)?;
    }
    let format = parsed
        .value("format")
        .map(|value| value.to_string_lossy().into_owned());
    let wanted = parsed
        .value("points-at")
        .map(|value| resolve_object_name(repo, &value.to_string_lossy()))
        .transpose()?;
    let mut rows = repo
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
            let flags = if ignore_case {
                ori_core::wildmatch::WM_CASEFOLD
            } else {
                0
            };
            if !patterns.is_empty()
                && !patterns
                    .iter()
                    .any(|p| wildmatch_str(p, short, flags) || short.starts_with(&format!("{p}/")))
            {
                return None;
            }
            if wanted.is_some_and(|wanted| wanted != oid) {
                return None;
            }
            Some((name, oid))
        })
        .collect::<Vec<_>>();
    super::for_each_ref::filter_reachability(repo, &mut rows, &filter_args)?;
    super::for_each_ref::sort_ref_rows_with_case(repo, &mut rows, &sort_keys, ignore_case);
    if let Some(format) = format {
        for (full_name, oid) in rows {
            let rendered = super::for_each_ref::format_ref(repo, &full_name, oid, &format)?;
            if !rendered.is_empty() || !parsed.is_set("omit-empty") {
                super::for_each_ref::print_line(&rendered)?;
            }
        }
        return Ok(());
    }
    let column_mode = if verbose == 0 {
        parsed
            .value("column")
            .map(|value| value.to_string_lossy().into_owned())
            .or_else(|| {
                if parsed.is_set("column") {
                    Some("column".to_owned())
                } else {
                    config
                        .value("column.branch")
                        .or_else(|| config.value("column.ui"))
                        .map(str::to_owned)
                }
            })
            .and_then(|value| {
                value
                    .split_whitespace()
                    .find(|mode| matches!(*mode, "column" | "row" | "dense"))
                    .map(str::to_owned)
            })
    } else {
        None
    };
    if let Some(mode) = column_mode {
        let names = rows
            .iter()
            .map(|(full_name, _)| {
                let name = full_name
                    .strip_prefix("refs/heads/")
                    .or_else(|| full_name.strip_prefix("refs/remotes/"))
                    .unwrap_or(full_name);
                let marker =
                    if full_name.starts_with("refs/heads/") && current.as_deref() == Some(name) {
                        "* "
                    } else {
                        "  "
                    };
                format!("{marker}{name}")
            })
            .collect::<Vec<_>>();
        let width = std::env::var("COLUMNS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(77);
        let render_mode = format!("branch-{mode}");
        for line in super::for_each_ref::render_columns(&names, &render_mode, width) {
            println!("{line}");
        }
        return Ok(());
    }
    let symbolic_remote_refs = if all || remotes {
        repo.enumerate_ref_values()?
            .into_iter()
            .filter_map(|(name, value)| {
                let RefValue::Symbolic(target) = value else {
                    return None;
                };
                name.starts_with("refs/remotes/").then_some((name, target))
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let symbolic_names = symbolic_remote_refs
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    rows.retain(|(name, _)| !symbolic_names.contains(name.as_str()));
    let detached = if current.is_none() && (all || remotes || verbose > 0) {
        repo.resolve_ref("HEAD").ok().map(|oid| {
            let text = unique_abbreviation(repo, oid, abbrev).unwrap_or_else(|_| oid.to_string());
            let has_checkout_reflog = fs::read(repo.git_dir.join("logs/HEAD")).is_ok_and(|log| {
                log.windows(b"checkout: moving from".len())
                    .any(|window| window == b"checkout: moving from")
            });
            let name = if has_checkout_reflog {
                format!("(HEAD detached at {text})")
            } else {
                "(no branch)".to_owned()
            };
            (oid, name, text)
        })
    } else {
        None
    };
    let display_name = |full_name: &str| {
        if let Some(local) = full_name.strip_prefix("refs/heads/") {
            local.to_owned()
        } else if let Some(remote) = full_name.strip_prefix("refs/remotes/") {
            if all {
                format!("remotes/{remote}")
            } else {
                remote.to_owned()
            }
        } else {
            full_name.to_owned()
        }
    };
    let width = rows
        .iter()
        .map(|(name, _)| display_name(name).len())
        .chain(
            symbolic_remote_refs
                .iter()
                .map(|(name, _)| display_name(name).len()),
        )
        .chain(detached.iter().map(|(_, name, _)| name.len()))
        .max()
        .unwrap_or(0);
    if let Some((oid, name, oid_text)) = detached {
        if verbose > 0 {
            let subject = repo
                .read_object(&oid)
                .ok()
                .filter(|object| object.kind == ObjectKind::Commit)
                .map(|object| commit_subject(&object.data))
                .unwrap_or_default();
            println!("* {name:<width$} {oid_text} {subject}");
        } else {
            println!("* {name}");
        }
    }
    let mut remotes = rows
        .iter()
        .filter(|(name, _)| name.starts_with("refs/remotes/"))
        .map(|(name, oid)| (name.clone(), Some(*oid), None::<String>))
        .collect::<Vec<_>>();
    remotes.extend(
        symbolic_remote_refs
            .into_iter()
            .map(|(name, target)| (name, None, Some(target))),
    );
    remotes.sort_by(|left, right| left.0.cmp(&right.0));
    let mut ordered_rows = rows
        .into_iter()
        .filter(|(name, _)| name.starts_with("refs/heads/"))
        .map(|(name, oid)| (name, Some(oid), None))
        .collect::<Vec<_>>();
    ordered_rows.extend(remotes);
    for (full_name, oid, symbolic_target) in ordered_rows {
        let name = display_name(&full_name);
        if let Some(target) = symbolic_target {
            let target = target.strip_prefix("refs/remotes/").unwrap_or(&target);
            if verbose > 0 {
                println!("  {name:<width$} -> {target}");
            } else {
                println!("  {name}");
            }
            continue;
        }
        let oid = oid.expect("non-symbolic branch has an object id");
        let current_branch =
            full_name.starts_with("refs/heads/") && current.as_deref() == Some(name.as_str());
        let marker = if current_branch { "* " } else { "  " };
        if verbose > 0 {
            let mut oid_text = oid.to_string();
            oid_text.truncate(abbrev.min(oid_text.len()));
            let subject = repo
                .read_object(&oid)
                .ok()
                .filter(|object| object.kind == ObjectKind::Commit)
                .map(|object| commit_subject(&object.data))
                .unwrap_or_default();
            let tracking = super::for_each_ref::upstream_status(repo, &full_name)
                .map(|(upstream, status)| {
                    let short = upstream.strip_prefix("refs/remotes/").unwrap_or(&upstream);
                    let details = status.trim_start_matches('[').trim_end_matches(']');
                    if verbose > 1 {
                        if details.is_empty() {
                            format!(" [{short}]")
                        } else {
                            format!(" [{short}: {details}]")
                        }
                    } else if details.is_empty() {
                        String::new()
                    } else {
                        format!(" [{details}]")
                    }
                })
                .unwrap_or_default();
            println!("{marker}{name:<width$} {oid_text}{tracking} {subject}");
        } else {
            println!("{marker}{name}");
        }
    }
    Ok(())
}
pub(super) fn unique_abbreviation(
    repo: &Repository,
    oid: ori_core::ObjectId,
    minimum: usize,
) -> Result<String> {
    let full = oid.to_hex();
    let objects = repo.all_object_ids()?;
    for length in minimum.max(4)..=full.len() {
        let prefix = &full[..length];
        if objects
            .iter()
            .filter(|candidate| candidate.to_hex().starts_with(prefix))
            .count()
            == 1
        {
            return Ok(prefix.to_owned());
        }
    }
    Ok(full)
}

pub(super) fn commit_subject(data: &[u8]) -> String {
    let crlf = data
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| (position, 4));
    let lf = data
        .windows(2)
        .position(|window| window == b"\n\n")
        .map(|position| (position, 2));
    let message = match (crlf, lf) {
        (Some((crlf_position, _)), Some((lf_position, lf_len))) if lf_position < crlf_position => {
            &data[lf_position + lf_len..]
        }
        (Some((position, length)), _) => &data[position + length..],
        (None, Some((position, length))) => &data[position + length..],
        (None, None) => &[][..],
    };
    String::from_utf8_lossy(message)
        .lines()
        .map(str::trim_end)
        .take_while(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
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
        if !remotes && branch_is_being_rebased(repo, &refname) {
            return Err(Error::fatal(format!(
                "Cannot delete branch '{name}' while it is being rebased"
            )));
        }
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
fn branch_is_being_rebased(repo: &Repository, refname: &str) -> bool {
    let mut git_dirs = Vec::new();
    if let Ok(worktrees) = fs::read_dir(repo.common_dir.join("worktrees")) {
        git_dirs.extend(worktrees.flatten().map(|worktree| worktree.path()));
    }
    git_dirs.into_iter().any(|git_dir| {
        let head_is_symbolic = fs::read_to_string(git_dir.join("HEAD"))
            .is_ok_and(|head| head.trim_start().starts_with("ref: "));
        !head_is_symbolic
            && ["rebase-merge", "rebase-apply"].into_iter().any(|layout| {
                fs::read_to_string(git_dir.join(layout).join("head-name"))
                    .is_ok_and(|head_name| head_name.trim() == refname)
            })
    })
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
