use std::fs;
use std::path::{Path, PathBuf};

use ori_core::config::{Config, is_true, write_lockfile};
use ori_core::repo::Repository;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs, ParsedOption};

pub(super) const USAGE: &str =
    "usage: git maintenance <run|start|stop|register|unregister|is-needed> [<options>]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::string_list(
        None,
        "task",
        "task",
        false,
        "run the given maintenance task",
    ),
    Opt::boolean(None, "auto", false, "run only when maintenance is needed"),
    Opt::boolean(None, "scheduled", false, "run scheduled maintenance"),
    Opt::boolean(None, "force", false, "force unregister"),
    Opt::string(
        None,
        "scheduler",
        "scheduler",
        false,
        "select a background scheduler",
    ),
    Opt::string(
        None,
        "config-file",
        "file",
        false,
        "use this configuration file",
    ),
    Opt::boolean(Some('q'), "quiet", false, "suppress progress reporting"),
    Opt::boolean(Some('h'), "help", false, "show the help"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    let action = parsed
        .arguments
        .first()
        .and_then(|value| value.to_str())
        .ok_or_else(|| Error::Usage(format!("{USAGE}\n")))?;
    match action {
        "run" => run_tasks(&repo, &parsed),
        "is-needed" => {
            if maintenance_needed(&repo, &parsed)? {
                Ok(())
            } else {
                Err(Error::Exit(1, String::new()))
            }
        }
        "register" => register(&repo, &parsed),
        "unregister" => unregister(&repo, &parsed),
        "start" | "stop" => Err(Error::fatal(
            "background scheduler integration is not supported",
        )),
        _ => Err(Error::Usage(format!(
            "unknown subcommand: {action}\n{USAGE}"
        ))),
    }
}

fn task_names(repo: &Repository, parsed: &ParsedArgs) -> Result<Vec<String>> {
    let explicit = parsed
        .values("task")
        .into_iter()
        .filter_map(|value| value.to_str().map(str::to_owned))
        .collect::<Vec<_>>();
    if !explicit.is_empty() {
        return Ok(explicit);
    }
    let config = Config::read_all(Some(repo))?;
    let known = [
        "gc",
        "commit-graph",
        "loose-objects",
        "incremental-repack",
        "pack-refs",
    ];
    Ok(known
        .into_iter()
        .filter(|task| {
            config
                .value(&format!("maintenance.{task}.enabled"))
                .is_some_and(is_true)
                || (*task == "gc" && config.value("maintenance.gc.enabled").is_none())
        })
        .map(str::to_owned)
        .collect())
}

fn maintenance_needed(repo: &Repository, parsed: &ParsedArgs) -> Result<bool> {
    for task in task_names(repo, parsed)? {
        match task.as_str() {
            "gc" => {
                let mut gc = ParsedArgs::default();
                gc.options.push(ParsedOption {
                    name: "auto".into(),
                    value: None,
                    negated: false,
                });
                if super::gc::auto_needed(repo)? {
                    return Ok(true);
                }
            }
            "commit-graph" => {
                if !repo.objects_dir().join("info/commit-graph").is_file() {
                    return Ok(true);
                }
            }
            "loose-objects" => {
                if !super::pack_support::loose_ids(repo)?.is_empty() {
                    return Ok(true);
                }
            }
            "incremental-repack" => {
                let packs = fs::read_dir(repo.objects_dir().join("pack"))
                    .map(|entries| {
                        entries
                            .flatten()
                            .filter(|entry| {
                                entry.path().extension().and_then(|ext| ext.to_str())
                                    == Some("pack")
                            })
                            .count()
                    })
                    .unwrap_or(0);
                if packs > 1 {
                    return Ok(true);
                }
            }
            "pack-refs" => {}
            other => return Err(Error::fatal(format!("unknown maintenance task: {other}"))),
        }
    }
    Ok(false)
}

fn run_tasks(repo: &Repository, parsed: &ParsedArgs) -> Result<()> {
    if parsed.is_set("auto") && !maintenance_needed(repo, parsed)? {
        return Ok(());
    }
    for task in task_names(repo, parsed)? {
        match task.as_str() {
            "gc" => super::gc::run(ParsedArgs::default())?,
            "commit-graph" => {
                let mut args = ParsedArgs::default();
                args.arguments.push("write".into());
                super::commit_graph::run(args)?;
                let mut args = ParsedArgs::default();
                args.arguments.push("verify".into());
                super::commit_graph::run(args)?;
            }
            "loose-objects" => {
                let mut repack = ParsedArgs::default();
                repack.options.push(ParsedOption {
                    name: "quiet".into(),
                    value: None,
                    negated: false,
                });
                super::repack::run(repack)?;
            }
            "incremental-repack" => {
                let mut args = ParsedArgs::default();
                args.arguments.push("expire".into());
                super::multi_pack_index::run(args)?;
                let mut args = ParsedArgs::default();
                args.arguments.push("repack".into());
                super::multi_pack_index::run(args)?;
                let mut args = ParsedArgs::default();
                args.arguments.push("write".into());
                super::multi_pack_index::run(args)?;
            }
            "pack-refs" => repo.pack_refs(false, false)?,
            other => return Err(Error::fatal(format!("unknown maintenance task: {other}"))),
        }
    }
    Ok(())
}

fn config_path(parsed: &ParsedArgs) -> PathBuf {
    parsed
        .value("config-file")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("GIT_CONFIG_GLOBAL").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".gitconfig")))
        .unwrap_or_else(|| PathBuf::from(".gitconfig"))
}

fn register(repo: &Repository, parsed: &ParsedArgs) -> Result<()> {
    let path = config_path(parsed);
    let old = fs::read_to_string(&path).unwrap_or_default();
    let repo_path = repo
        .common_dir
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let present = Config::parse(&old, path.display().to_string(), "global")?
        .get_all("maintenance.repo")
        .iter()
        .any(|entry| entry.value.as_deref() == Some(repo.common_dir.to_string_lossy().as_ref()));
    let mut updated = old;
    if !present {
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(&format!("\n[maintenance]\n\trepo = \"{repo_path}\"\n"));
    }
    let config = Config::parse(&updated, path.display().to_string(), "global")?;
    if config.value("maintenance.strategy").is_none() {
        updated.push_str("\n[maintenance]\n\tstrategy = incremental\n");
    }
    if config.value("maintenance.auto").is_none() {
        updated.push_str("\n[maintenance]\n\tauto = false\n");
    }
    write_lockfile(&path, updated.as_bytes())
}

fn unregister(repo: &Repository, parsed: &ParsedArgs) -> Result<()> {
    let path = config_path(parsed);
    let old = fs::read_to_string(&path).unwrap_or_default();
    let repo_value = repo.common_dir.to_string_lossy();
    let mut section = String::new();
    let mut removed = false;
    let mut output = String::new();
    for line in old.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed[1..trimmed.len() - 1]
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
        }
        let is_repo = section == "maintenance"
            && trimmed.to_ascii_lowercase().starts_with("repo")
            && trimmed
                .split_once('=')
                .is_some_and(|(_, value)| value.trim().trim_matches('"') == repo_value);
        if is_repo {
            removed = true;
            continue;
        }
        output.push_str(line);
        output.push('\n');
    }
    if !removed && !parsed.is_set("force") {
        return Err(Error::fatal("repository is not registered for maintenance"));
    }
    write_lockfile(&path, output.as_bytes())
}

#[allow(dead_code)]
fn _path(_: &Path) {}
