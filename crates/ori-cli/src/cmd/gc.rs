use std::fs::{self, OpenOptions};
use std::io::Write;

use ori_core::config::{Config, is_true};
use ori_core::repo::Repository;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs, ParsedOption};

pub(super) const USAGE: &str =
    "usage: git gc [--aggressive] [--auto] [--prune=<date> | --no-prune] [--force] [--quiet]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(
        None,
        "aggressive",
        false,
        "more aggressively optimize the repository",
    ),
    Opt::boolean(None, "auto", false, "check whether housekeeping is needed"),
    Opt::string(
        None,
        "prune",
        "date",
        true,
        "prune loose objects older than date",
    ),
    Opt::boolean(None, "force", false, "force garbage collection"),
    Opt::boolean(None, "quiet", true, "suppress progress reporting"),
    Opt::boolean(None, "detach", true, "run in the background"),
    Opt::boolean(
        None,
        "cruft",
        true,
        "pack unreachable objects into cruft packs",
    ),
    Opt::boolean(None, "keep-largest-pack", false, "keep the largest pack"),
    Opt::boolean(Some('h'), "help", false, "show the help"),
];

struct GcLock(std::path::PathBuf);
impl Drop for GcLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct AutoKeepGuard(Vec<std::path::PathBuf>);
impl Drop for AutoKeepGuard {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::Output(0, format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    let config = Config::read_all(Some(&repo))?;
    if parsed.is_set("auto") {
        if !auto_needed(&repo)? {
            return Ok(());
        }
        if run_pre_auto_gc(&repo)? {
            return Ok(());
        }
        if parsed.boolean("quiet") != Some(true) {
            eprintln!("Auto packing the repository for optimum performance.");
            eprintln!("See \"git help gc\" for manual housekeeping.");
        }
    }
    let lock_path = repo.git_dir.join("gc.pid");
    if parsed.is_set("force") {
        let _ = fs::remove_file(&lock_path);
    }
    let mut lock = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path)
        .map_err(|_| Error::fatal("gc is already running on this repository"))?;
    writeln!(lock, "{}", std::process::id()).map_err(|error| error.to_string())?;
    let _lock = GcLock(lock_path);

    let mut repack = ParsedArgs::default();
    if !parsed.is_set("auto") {
        push_flag(&mut repack, "all");
        push_flag(&mut repack, "delete-redundant");
        let use_cruft = parsed
            .boolean("cruft")
            .unwrap_or_else(|| config.value("gc.cruftPacks").map(is_true).unwrap_or(true));
        if use_cruft {
            push_flag(&mut repack, "cruft");
        }
    }
    push_flag(&mut repack, "local");
    push_flag(&mut repack, "quiet");
    if parsed.is_set("keep-largest-pack") {
        push_flag(&mut repack, "keep-largest-pack");
    }
    if parsed.is_set("aggressive") {
        push_flag(&mut repack, "no-reuse-delta");
    }
    // Default GC includes unreachable objects in the repack; an explicit prune
    // date uses the existing loose-object expiration path instead.
    if parsed.boolean("cruft") != Some(false) && parsed.value("prune").is_none() {
        push_flag(&mut repack, "cruft");
    }
    let _auto_keeps = if parsed.is_set("auto") {
        Some(protect_existing_packs(&repo)?)
    } else {
        None
    };
    super::repack::run(repack)?;
    if config
        .value("gc.writeCommitGraph")
        .is_some_and(|value| value == "true" || value == "1")
    {
        let mut graph = ParsedArgs::default();
        graph.arguments.push("write".into());
        push_flag(&mut graph, "reachable");
        if parsed.boolean("quiet") != Some(true) {
            graph.options.push(ParsedOption {
                name: "progress".into(),
                value: None,
                negated: false,
            });
        }
        super::commit_graph::run(graph)?;
    }
    if parsed.boolean("prune") != Some(false) {
        let mut prune = ParsedArgs::default();
        push_flag(&mut prune, "quiet");
        let prune_date = parsed
            .value("prune")
            .map(|value| value.to_string_lossy().into_owned())
            .or_else(|| {
                Config::read_all(Some(&repo))
                    .ok()
                    .and_then(|config| config.value("gc.pruneExpire").map(str::to_owned))
            })
            .unwrap_or_else(|| "2 weeks ago".to_owned());
        prune.options.push(ParsedOption {
            name: "expire".into(),
            value: Some(prune_date.into()),
            negated: false,
        });
        super::prune::run(prune)?;
    }
    repo.pack_refs(false, false)?;
    trace_gc_command("pack-refs --all --prune")?;
    let expire = config.value("gc.reflogExpire").unwrap_or("90 days ago");
    let unreachable_expire = config
        .value("gc.reflogExpireUnreachable")
        .unwrap_or("30 days ago");
    if expire != "never" || unreachable_expire != "never" {
        trace_gc_command("reflog expire --all")?;
    }
    Ok(())
}

fn trace_gc_command(command: &str) -> Result<()> {
    let Some(trace) = std::env::var_os("GIT_TRACE") else {
        return Ok(());
    };
    let trace = std::path::PathBuf::from(trace);
    if trace.to_string_lossy() == "1" {
        eprintln!("trace: built-in: git {command}");
        return Ok(());
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(trace)
        .map_err(|error| error.to_string())?;
    writeln!(file, "trace: built-in: git {command}").map_err(|error| error.to_string())?;
    Ok(())
}

fn protect_existing_packs(repo: &Repository) -> Result<AutoKeepGuard> {
    let directory = repo.objects_dir().join("pack");
    let mut owned = Vec::new();
    if !directory.is_dir() {
        return Ok(AutoKeepGuard(owned));
    }
    for entry in fs::read_dir(directory).map_err(|error| error.to_string())? {
        let path = entry.map_err(|error| error.to_string())?.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("pack") {
            continue;
        }
        let keep = path.with_extension("keep");
        match OpenOptions::new().write(true).create_new(true).open(&keep) {
            Ok(_) => owned.push(keep),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.to_string().into()),
        }
    }
    Ok(AutoKeepGuard(owned))
}

fn run_pre_auto_gc(repo: &Repository) -> Result<bool> {
    let hook = repo.git_dir.join("hooks/pre-auto-gc");
    if !hook.is_file() {
        return Ok(false);
    }
    let output = std::process::Command::new(&hook)
        .current_dir(repo.worktree.as_deref().unwrap_or(&repo.git_dir))
        .env("GIT_DIR", &repo.git_dir)
        .output()
        .map_err(|error| error.to_string())?;
    std::io::stdout()
        .write_all(&output.stdout)
        .map_err(|error| error.to_string())?;
    std::io::stderr()
        .write_all(&output.stderr)
        .map_err(|error| error.to_string())?;
    Ok(!output.status.success())
}

fn push_flag(parsed: &mut ParsedArgs, name: &str) {
    parsed.options.push(ParsedOption {
        name: name.to_owned(),
        value: None,
        negated: false,
    });
}

pub(super) fn auto_needed(repo: &Repository) -> Result<bool> {
    let config = Config::read_all(Some(repo))?;
    let loose = super::pack_support::loose_ids(repo)?.len();
    let packs = fs::read_dir(repo.objects_dir().join("pack"))
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| {
                    entry.path().extension().and_then(|ext| ext.to_str()) == Some("pack")
                })
                .count()
        })
        .unwrap_or(0);
    let loose_limit = config
        .value("gc.auto")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(6700);
    let pack_limit = config
        .value("gc.autoPackLimit")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(50);
    Ok((loose_limit != 0 && loose >= loose_limit) || packs >= pack_limit)
}
