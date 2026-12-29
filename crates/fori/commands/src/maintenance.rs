//! Maintenance tasks share a lock in the primary object directory.
pub(super) mod background;
mod register;
use crate::effects::hooks::{Hook, Outcome};
use crate::{Context, ExitStatus, commit_graph, gc, reflog, refs};
use fori_core::{Error, FileMode, Lock, Reason, Result};
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Task {
    Graph,
    Loose,
    Geometric,
    Incremental,
    PackRefs,
    Expire,
    Rerere,
    Gc,
}

pub(super) fn show_progress(start: std::time::Instant) -> bool {
    let delay = std::env::var("GIT_PROGRESS_DELAY").ok().and_then(|v| v.parse().ok()).unwrap_or(2);
    start.elapsed().as_secs() >= delay
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    const USAGE: &str = "usage: git maintenance <subcommand> [<options>]\n";
    let Some((action, rest)) = args.split_first() else {
        eprintln!("error: need a subcommand\n{USAGE}");
        return Ok(ExitStatus::Usage);
    };
    if action == "-h" && rest.is_empty() {
        ctx.line(USAGE.as_bytes())?;
        return Ok(ExitStatus::Success);
    }
    if action == "register" || action == "unregister" {
        return register::run(ctx, rest, action == "unregister");
    }
    let query = action == "is-needed";
    if action != "run" && !query {
        if matches!(action.as_bytes(), b"start" | b"stop") || action.as_bytes().starts_with(b"-") {
            return Err(Error::unsupported("maintenance subcommand"));
        }
        eprintln!("error: unknown subcommand: `{}'\n{USAGE}", action.to_string_lossy());
        return Ok(ExitStatus::Usage);
    }
    let (child, rest) = if query { (false, rest) } else { background::enter(rest)? };
    let mut detach = false;
    let mut auto = false;
    let mut quiet = true;
    let mut scheduled = false;
    let mut tasks = Vec::new();
    let mut args = rest.iter();
    while let Some(arg) = args.next() {
        let task = match arg.as_bytes() {
            b"--auto" => {
                auto = true;
                continue;
            }
            b"--no-auto" => {
                auto = false;
                continue;
            }
            b"--quiet" if !query => {
                quiet = true;
                continue;
            }
            b"--no-quiet" if !query => {
                quiet = false;
                continue;
            }
            b"--detach" | b"--no-detach" if !query => {
                detach = arg == "--detach";
                continue;
            }
            b"--" if args.len() == 0 => break,
            raw if !query && (raw == b"--schedule" || raw.starts_with(b"--schedule=")) => {
                let Some(value) = raw.strip_prefix(b"--schedule=").or_else(|| args.next().map(|s| s.as_bytes())) else {
                    eprintln!("error: option `schedule' requires a value");
                    return Ok(ExitStatus::Usage);
                };
                if ![b"daily".as_slice(), b"hourly", b"weekly"].iter().any(|v| value.eq_ignore_ascii_case(v)) {
                    return Err(Error::invalid(format!(
                        "unrecognized --schedule argument '{}'",
                        String::from_utf8_lossy(value)
                    )));
                }
                scheduled = true;
                continue;
            }
            b"--task" => args.next().map(|s| s.as_bytes()),
            raw => raw.strip_prefix(b"--task="),
        };
        let name = task.ok_or_else(|| Error::unsupported("maintenance task or option"))?;
        let task = match name {
            t if t.eq_ignore_ascii_case(b"commit-graph") => Task::Graph,
            t if t.eq_ignore_ascii_case(b"pack-refs") => Task::PackRefs,
            t if t.eq_ignore_ascii_case(b"loose-objects") => Task::Loose,
            t if t.eq_ignore_ascii_case(b"geometric-repack") => Task::Geometric,
            t if t.eq_ignore_ascii_case(b"incremental-repack") => Task::Incremental,
            t if t.eq_ignore_ascii_case(b"reflog-expire") => Task::Expire,
            t if t.eq_ignore_ascii_case(b"gc") => Task::Gc,
            t if t.eq_ignore_ascii_case(b"rerere-gc") => Task::Rerere,
            t if [b"prefetch".as_slice(), b"worktree-prune"].iter().any(|v| t.eq_ignore_ascii_case(v)) => {
                return Err(Error::unsupported("maintenance task or option"));
            }
            _ => {
                eprintln!("error: '{}' is not a valid task", String::from_utf8_lossy(name));
                return Ok(ExitStatus::Usage);
            }
        };
        if tasks.contains(&task) {
            eprintln!("error: task '{}' cannot be selected multiple times", String::from_utf8_lossy(name));
            return Ok(ExitStatus::Usage);
        }
        tasks.push(task);
    }
    if scheduled {
        if auto || !tasks.is_empty() {
            let option = if auto { "--auto" } else { "--task=" };
            return Err(Error::invalid(format!("options '{option}' and '--schedule=' cannot be used together")));
        }
        return Err(Error::unsupported("scheduled maintenance"));
    }
    if query && !auto {
        return Ok(ExitStatus::Success);
    }
    if tasks.is_empty() {
        tasks = configured(ctx)?;
    }
    if query {
        let due = match ctx.repo.layout.format {
            fori_core::Format::Sha1 => needed::<fori_core::Sha1>(ctx, &tasks)?,
            fori_core::Format::Sha256 => needed::<fori_core::Sha256>(ctx, &tasks)?,
        };
        return Ok(if due { ExitStatus::Success } else { ExitStatus::Failure });
    }
    if tasks.is_empty() {
        return Ok(ExitStatus::Success);
    }
    // A re-exec turns an unsupported error into a child exit status, which
    // would commit the parent's deferred trace even though no task ran.
    if detach && tasks.contains(&Task::Rerere) {
        return Err(Error::unsupported("detached rerere maintenance"));
    }
    if detach
        && !child
        && tasks.iter().any(|t| matches!(t, Task::Graph | Task::Gc | Task::Loose | Task::Geometric | Task::Incremental))
    {
        check_combination(&tasks)?;
        return background::spawn(ctx, "maintenance", rest);
    }
    let run = Invocation { auto, quiet, child };
    match ctx.repo.layout.format {
        fori_core::Format::Sha1 => dispatch::<fori_core::Sha1>(ctx, run, &tasks),
        fori_core::Format::Sha256 => dispatch::<fori_core::Sha256>(ctx, run, &tasks),
    }
}

fn needed<H: fori_core::HashKind>(ctx: &Context<'_>, tasks: &[Task]) -> Result<bool> {
    let cfg = &ctx.repo.config;
    let root = &ctx.repo.layout.objects_dir;
    for task in tasks {
        let due = match task {
            Task::Graph => match graph_limit(ctx, true)? {
                Some(limit) => commit_graph::needed::<H>(ctx, limit)?,
                None => false,
            },
            Task::Expire => expire_due::<H>(ctx)?,
            Task::Rerere => crate::rerere::gc_needed::<H>(ctx)?,
            Task::Gc => gc::automatic::<H>(ctx)?.is_some(),
            Task::Geometric => crate::repack::geometric_due::<H>(ctx, true)?.is_some(),
            Task::Loose => {
                let limit = cfg.integer("maintenance.loose-objects.auto", 100)?;
                let mut count = 0i64;
                if limit > 0 {
                    crate::count_objects::loose_files::<H>(root, |_, id| {
                        count = count.saturating_add(i64::from(id.is_some()));
                        Ok(())
                    })?;
                }
                limit != 0 && count >= limit
            }
            Task::Incremental => {
                let limit = cfg.integer("maintenance.incremental-repack.auto", 10)?;
                if !cfg.boolean("core.multipackindex", true)? || limit == 0 {
                    continue;
                }
                if limit < 0 {
                    return Ok(true);
                }
                let store = ctx.objects::<H>()?;
                let mut count = 0i64;
                for dir in store.dirs() {
                    let indexed = store.visit_multi_pack_index(dir, |_, _| ())?;
                    let packs = crate::prune_packed::midx_catalogs::<H>(&dir.join("pack"))?;
                    count = count.saturating_add(packs.len().saturating_sub(indexed.len()) as i64);
                }
                count >= limit
            }
            Task::PackRefs => match ctx.repo.layout.ref_storage {
                fori_repo::RefStorage::Files => crate::effects::refs::files::<H>(ctx)?.pack_required(|_| true)?,
                fori_repo::RefStorage::Reftable => crate::effects::refs::tables::<H>(ctx)?.optimize_required()?,
            },
        };
        if due {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn automatic<H: fori_core::HashKind>(ctx: &mut Context<'_>, detach: bool) -> Result<ExitStatus> {
    if detach {
        return run(ctx, &["run".into(), "--auto".into(), "--quiet".into(), "--detach".into()]);
    }
    let tasks = configured(ctx)?;
    dispatch::<H>(ctx, Invocation { auto: true, quiet: true, child: false }, &tasks)
}

fn check_combination(tasks: &[Task]) -> Result<()> {
    if tasks.len() > 1 && tasks.iter().any(|t| matches!(t, Task::Gc | Task::Loose | Task::Incremental | Task::Rerere)) {
        return Err(Error::unsupported("combined maintenance tasks"));
    }
    Ok(())
}

fn dispatch<H: fori_core::HashKind>(ctx: &mut Context<'_>, run: Invocation, tasks: &[Task]) -> Result<ExitStatus> {
    check_combination(tasks)?;
    match tasks {
        [] => Ok(ExitStatus::Success),
        [Task::Graph] => graph(ctx, run),
        [Task::Gc] => gc::maintenance(ctx, run),
        [Task::Loose] => crate::repack::loose_objects::<H>(ctx, run),
        [Task::Rerere] => {
            if run.auto && !crate::rerere::gc_needed::<H>(ctx)? {
                return Ok(ExitStatus::Success);
            }
            let Some(_lock) = run.acquire(ctx)? else { return Ok(ExitStatus::Success) };
            let _task = fori_core::trace::region("maintenance", "rerere-gc");
            let mut args = vec!["gc".into()];
            if run.auto {
                args.push("--skip-locked".into());
            }
            fori_core::trace::builtin("rerere", &args);
            crate::rerere::run(ctx, &args)
        }
        [Task::Incremental] if run.auto && !needed::<H>(ctx, tasks)? => Ok(ExitStatus::Success),
        [Task::Incremental] => crate::multi_pack_index::incremental::<H>(ctx, run),
        _ => group::<H>(ctx, run, tasks),
    }
}

// Git builtin/gc.c: the incremental strategy uses GC for unscheduled
// runs. Explicit --task selections bypass all strategy overrides.
fn configured(ctx: &Context<'_>) -> Result<Vec<Task>> {
    let cfg = &ctx.repo.config;
    let strategy = cfg.get("maintenance.strategy").unwrap_or(b"geometric");
    let geometric = strategy.eq_ignore_ascii_case(b"geometric");
    if !geometric && !strategy.eq_ignore_ascii_case(b"incremental") && !strategy.eq_ignore_ascii_case(b"gc") {
        return Err(Error::invalid(format!("unknown maintenance strategy: '{}'", String::from_utf8_lossy(strategy))));
    }
    if cfg.boolean("maintenance.rerere-gc.enabled", geometric)?
        || cfg.boolean("maintenance.worktree-prune.enabled", geometric)?
    {
        gc::check_auxiliary(ctx)?;
    }
    if cfg.boolean("maintenance.prefetch.enabled", false)? {
        return Err(Error::unsupported("configured maintenance task"));
    }
    let mut tasks = Vec::new();
    for (name, task, default) in [
        ("loose-objects", Task::Loose, false),
        ("incremental-repack", Task::Incremental, false),
        ("geometric-repack", Task::Geometric, geometric),
        ("gc", Task::Gc, !geometric),
        ("commit-graph", Task::Graph, geometric),
        ("pack-refs", Task::PackRefs, geometric),
        ("reflog-expire", Task::Expire, geometric),
    ] {
        if cfg.boolean(&format!("maintenance.{name}.enabled"), default)? {
            tasks.push(task);
        }
    }
    Ok(tasks)
}

pub(super) fn preflight_refs<H: fori_core::HashKind>(ctx: &Context<'_>) -> Result<()> {
    crate::effects::refs::store::<H>(ctx)?;
    refs::verify_stores::<H>(ctx, false)
}

fn graph(ctx: &Context<'_>, run: Invocation) -> Result<ExitStatus> {
    if let Some(threshold) = graph_limit(ctx, run.auto)? {
        commit_graph::maintain(ctx, GraphTask { threshold, run: Some(run) })
    } else {
        Ok(ExitStatus::Success)
    }
}

fn graph_limit(ctx: &Context<'_>, auto: bool) -> Result<Option<usize>> {
    let threshold = if auto {
        let limit = ctx.repo.config.integer("maintenance.commit-graph.auto", 100)?;
        if limit == 0 {
            return Ok(None);
        }
        usize::try_from(limit.max(0)).map_err(|_| Error::invalid("invalid graph threshold"))?
    } else {
        0
    };
    Ok(Some(threshold))
}

pub(super) struct GraphTask {
    pub(super) threshold: usize,
    // Combined tasks already hold maintenance.lock during foreground work.
    pub(super) run: Option<Invocation>,
}

fn expire_due<H: fori_core::HashKind>(ctx: &Context<'_>) -> Result<bool> {
    let limit = ctx.repo.config.integer("maintenance.reflog-expire.auto", 100)?;
    if limit <= 0 {
        return Ok(limit < 0);
    }
    let store = crate::effects::refs::store::<H>(ctx)?;
    let key = fori_refs::RefName::new(b"HEAD")?;
    if !store.reflog_exists(key)? {
        return Ok(false);
    }
    let policy = reflog::expire::Policy::new(ctx, [None, None])?;
    let cut = policy.cut(ctx, store.as_ref(), key)?;
    let mut count = 0;
    for (pos, row) in store.reflog(key)?.checked_entries().rev().enumerate() {
        if cut.removes(pos, &row?) {
            count += 1;
            if count >= limit {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn group<H: fori_core::HashKind>(ctx: &mut Context<'_>, run: Invocation, tasks: &[Task]) -> Result<ExitStatus> {
    preflight_refs::<H>(ctx)?;
    let expire = tasks.contains(&Task::Expire) && (!run.auto || expire_due::<H>(ctx)?);
    if expire {
        let status = reflog::run(ctx, &["expire".into(), "--all".into(), "--dry-run".into()])?;
        if status != ExitStatus::Success {
            return Ok(status);
        }
    }
    let mut packs = if tasks.contains(&Task::Geometric) {
        crate::repack::geometric_task::<H>(ctx, run.auto, expire)?
    } else {
        None
    };
    // A shared repository can still run automatic maintenance when the
    // graph is below threshold. Refuse a due graph before any other task.
    let graph = if tasks.contains(&Task::Graph)
        && (!run.auto || ctx.storage()?.shared_repository == 0 || needed::<H>(ctx, &[Task::Graph])?)
    {
        commit_graph::check_layout(ctx, &ctx.repo.layout.objects_dir)?;
        graph_limit(ctx, run.auto)?
    } else {
        None
    };
    // Git evaluates the auto condition before scheduling a foreground
    // task, even when another task already qualified the whole run.
    let pack_refs = tasks.contains(&Task::PackRefs) && (!run.auto || needed::<H>(ctx, &[Task::PackRefs])?);
    if run.auto && packs.is_none() && !expire {
        if !pack_refs && graph.is_none() {
            return Ok(ExitStatus::Success);
        }
        let hooks = fori_repo::Hooks::new(&ctx.repo)?;
        if (hooks.find("pre-auto-gc").is_some() || hooks.configured("pre-auto-gc")?.next().is_some())
            && !needed::<H>(ctx, tasks)?
        {
            return Ok(ExitStatus::Success);
        }
    }
    let Some(_lock) = run.acquire(ctx)? else { return Ok(ExitStatus::Success) };
    for task in tasks {
        let status = match task {
            Task::PackRefs if pack_refs => {
                let _task = fori_core::trace::region("maintenance foreground", "pack-refs");
                let mut args = vec!["--all".into(), "--prune".into()];
                if run.auto {
                    args.push("--auto".into());
                }
                fori_core::trace::builtin("pack-refs", &args);
                refs::pack(ctx, &args)?
            }
            Task::Expire if expire => {
                let _task = fori_core::trace::region("maintenance foreground", "reflog-expire");
                let args = ["expire".into(), "--all".into()];
                fori_core::trace::builtin("reflog", &args);
                reflog::run(ctx, &args)?
            }
            _ => continue,
        };
        if status != ExitStatus::Success {
            return Ok(ExitStatus::Failure);
        }
    }
    if run.child {
        background::release(None)?;
    }
    for task in tasks {
        match task {
            Task::Geometric => {
                if let Some(prepared) = packs.take() {
                    let _task = fori_core::trace::region("maintenance", "geometric-repack");
                    prepared.run(ctx, None)?;
                }
            }
            Task::Graph => {
                if let Some(threshold) = graph {
                    commit_graph::maintain(ctx, GraphTask { threshold, run: None })?;
                }
            }
            _ => (),
        }
    }
    Ok(ExitStatus::Success)
}

#[derive(Clone, Copy)]
pub(super) struct Invocation {
    pub(super) auto: bool,
    pub(super) quiet: bool,
    pub(super) child: bool,
}
impl Invocation {
    pub(super) fn acquire(self, ctx: &Context<'_>) -> Result<Option<Lock>> {
        if self.auto {
            let hooks = fori_repo::Hooks::new(&ctx.repo)?;
            drop(hooks.configured("pre-auto-gc")?);
        }
        let path = ctx.repo.layout.objects_dir.join("maintenance");
        match Lock::take(&path, FileMode::Normal) {
            Ok(_) if self.auto && ctx.hook(Hook::PreAutoGc)? == Outcome::Veto => Ok(None),
            Ok(lock) => Ok(Some(lock)),
            Err(err) if matches!(err.reason(), Reason::Locked(_)) => {
                if !self.auto && !self.quiet {
                    eprintln!("warning: lock file '{}' exists, skipping maintenance", path.display());
                }
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }
}
