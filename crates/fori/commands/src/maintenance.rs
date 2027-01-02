//! Maintenance tasks share a lock in the primary object directory.
pub(super) mod background;
mod register;
mod usage;
use crate::effects::hooks::{Hook, Outcome};
use crate::{Context, ExitStatus, commit_graph, gc, prune_packed::Stamp, reflog, refs};
use fori_core::{Error, FileMode, Lock, Reason, Result};
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Task {
    Prefetch,
    Graph,
    Loose,
    Geometric,
    Incremental,
    PackRefs,
    Expire,
    Rerere,
    Worktrees,
    Gc,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Schedule {
    Hourly,
    Daily,
    Weekly,
}

// A failed warning must not look like a successful task. When already
// returning a failure, preserve its status even if stderr is unavailable.
pub(super) fn report(message: std::fmt::Arguments<'_>) -> Result<()> {
    writeln!(std::io::stderr().lock(), "{message}").map_err(|e| Error::io("write", "stderr", e))
}

fn schedule(value: &[u8]) -> Option<Schedule> {
    match value {
        s if s.eq_ignore_ascii_case(b"hourly") => Some(Schedule::Hourly),
        s if s.eq_ignore_ascii_case(b"daily") => Some(Schedule::Daily),
        s if s.eq_ignore_ascii_case(b"weekly") => Some(Schedule::Weekly),
        _ => None,
    }
}

pub(super) fn show_progress(start: std::time::Instant) -> bool {
    let delay = std::env::var("GIT_PROGRESS_DELAY").ok().and_then(|v| v.parse().ok()).unwrap_or(2);
    start.elapsed().as_secs() >= delay
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some((action, rest)) =
        args.split_first().filter(|(arg, _)| !matches!(arg.as_bytes(), b"--" | b"--end-of-options"))
    else {
        let _ = report(format_args!("error: need a subcommand"));
        return usage::Usage::Root.error();
    };
    if action == "register" || action == "unregister" {
        return register::run(ctx, rest, action == "unregister");
    }
    let query = action == "is-needed";
    if action != "run" && !query {
        if matches!(action.as_bytes(), b"start" | b"stop") {
            return Err(Error::unsupported("maintenance subcommand"));
        }
        if action != "-" && action.as_bytes().starts_with(b"-") {
            return usage::Usage::Root.unparsed(ctx, action.as_bytes());
        }
        let _ = report(format_args!("error: unknown subcommand: `{}'", action.to_string_lossy()));
        return usage::Usage::Root.error();
    }
    let usage = if query { usage::Usage::Query } else { usage::Usage::Run };
    let (child, rest) = if query { (false, rest) } else { background::enter(rest)? };
    let (watched, rest) = background::watched(rest)?;
    let mut detach = false;
    let mut auto = false;
    let mut quiet = true;
    let mut scheduled = None;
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
            b"--" | b"--end-of-options" => return usage.error(),
            b"--no-schedule" if !query => return Err(Error::invalid("--no-schedule is not allowed")),
            raw if !query && (raw == b"--schedule" || raw.starts_with(b"--schedule=")) => {
                let Some(value) = raw.strip_prefix(b"--schedule=").or_else(|| args.next().map(|s| s.as_bytes())) else {
                    let _ = report(format_args!("error: option `schedule' requires a value"));
                    return Ok(ExitStatus::Usage);
                };
                scheduled = Some(schedule(value).ok_or_else(|| {
                    Error::invalid(format!("unrecognized --schedule argument '{}'", String::from_utf8_lossy(value)))
                })?);
                continue;
            }
            b"--task" => {
                let Some(value) = args.next() else {
                    let _ = report(format_args!("error: option `task' requires a value"));
                    return Ok(ExitStatus::Usage);
                };
                Some(value.as_bytes())
            }
            raw => raw.strip_prefix(b"--task="),
        };
        let Some(name) = task else {
            if child || watched {
                return Err(Error::unsupported("maintenance task or option"));
            }
            return usage.unparsed(ctx, arg.as_bytes());
        };
        let task = match name {
            t if t.eq_ignore_ascii_case(b"commit-graph") => Task::Graph,
            t if t.eq_ignore_ascii_case(b"pack-refs") => Task::PackRefs,
            t if t.eq_ignore_ascii_case(b"loose-objects") => Task::Loose,
            t if t.eq_ignore_ascii_case(b"geometric-repack") => Task::Geometric,
            t if t.eq_ignore_ascii_case(b"incremental-repack") => Task::Incremental,
            t if t.eq_ignore_ascii_case(b"reflog-expire") => Task::Expire,
            t if t.eq_ignore_ascii_case(b"gc") => Task::Gc,
            t if t.eq_ignore_ascii_case(b"rerere-gc") => Task::Rerere,
            t if t.eq_ignore_ascii_case(b"worktree-prune") => Task::Worktrees,
            t if t.eq_ignore_ascii_case(b"prefetch") => Task::Prefetch,
            _ => {
                let _ = report(format_args!("error: '{}' is not a valid task", String::from_utf8_lossy(name)));
                return Ok(ExitStatus::Usage);
            }
        };
        if tasks.contains(&task) {
            let _ = report(format_args!(
                "error: task '{}' cannot be selected multiple times",
                String::from_utf8_lossy(name)
            ));
            return Ok(ExitStatus::Usage);
        }
        tasks.push(task);
    }
    if scheduled.is_some() && (auto || !tasks.is_empty()) {
        let option = if auto { "--auto" } else { "--task=" };
        return Err(Error::invalid(format!("options '{option}' and '--schedule=' cannot be used together")));
    }
    gc::defaults(ctx)?;
    let pack_tasks = !query
        && !child
        && !auto
        && !detach
        && !tasks.is_empty()
        && tasks.iter().all(|t| matches!(t, Task::Loose | Task::Incremental));
    if watched && !pack_tasks {
        return Err(Error::invalid("invalid supervised maintenance tasks"));
    }
    if tasks.is_empty() {
        tasks = configured(ctx, scheduled)?;
    }
    if query && !auto {
        return Ok(ExitStatus::Success);
    }
    if tasks.contains(&Task::Prefetch) && !auto {
        let remotes = crate::transfer::config::fetch_all_names(&ctx.repo.config)?;
        // Daily tasks can be disabled independently. Keep the preflighted order.
        let mut daily = [Task::Prefetch, Task::Loose, Task::Incremental, Task::Graph].into_iter();
        let supported = tasks.iter().all(|task| daily.any(|next| next == *task));
        // Fetch --all dispatches a single transfer after applying both skip settings.
        // Even an empty selection still runs fetch's configuration checks.
        if remotes.len() > 1
            || ((detach || !supported) && crate::transfer::config::ordered_names(&ctx.repo.config).next().is_some())
        {
            return Err(Error::unsupported("grouped or detached prefetch"));
        }
    }
    let due = |ctx: &Context<'_>| match ctx.repo.layout.format {
        fori_core::Format::Sha1 => check_tasks::<fori_core::Sha1>(ctx, &tasks, !query),
        fori_core::Format::Sha256 => check_tasks::<fori_core::Sha256>(ctx, &tasks, !query),
    };
    if query {
        return Ok(if due(ctx)? { ExitStatus::Success } else { ExitStatus::Failure });
    }
    let phase = if watched { Phase::Watched } else { Phase::Acquire };
    let run = Invocation { auto, quiet, child, companion: None, phase };
    if run.blocked(ctx)? || tasks.is_empty() {
        return Ok(ExitStatus::Success);
    }
    let execute = |ctx: &mut Context<'_>, invocation| match ctx.repo.layout.format {
        fori_core::Format::Sha1 => dispatch::<fori_core::Sha1>(ctx, invocation, &tasks),
        fori_core::Format::Sha256 => dispatch::<fori_core::Sha256>(ctx, invocation, &tasks),
    };
    if pack_tasks
        && !watched
        && (tasks != [Task::Incremental] || ctx.repo.config.boolean("core.multipackindex", true)?)
    {
        // Keep unsupported requests in the original process before starting a writer.
        let status = execute(ctx, Invocation { phase: Phase::Check, ..run })?;
        if status != ExitStatus::Success {
            return Ok(status);
        }
        return background::supervise(ctx, rest);
    }
    let cleanup = tasks.iter().any(|t| matches!(t, Task::Worktrees | Task::Rerere));
    let writer =
        tasks.iter().any(|t| matches!(t, Task::Graph | Task::Gc | Task::Loose | Task::Geometric | Task::Incremental));
    if detach && !child && (writer || cleanup) {
        check_combination(&tasks)?;
        // A refusal after re-exec would commit the parent's deferred trace.
        if !writer || (tasks.len() > 1 && tasks.iter().any(|task| matches!(task, Task::Loose | Task::Incremental))) {
            let status = execute(ctx, Invocation { phase: Phase::Check, ..run })?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
        }
        // Avoid a second process and repository discovery on the common idle path.
        // A worker that does run still replans against its own view.
        if auto && !due(ctx)? {
            return Ok(ExitStatus::Success);
        }
        return background::spawn(ctx, "maintenance", rest);
    }
    execute(ctx, run)
}

fn needed<H: fori_core::HashKind>(ctx: &Context<'_>, tasks: &[Task]) -> Result<bool> {
    check_tasks::<H>(ctx, tasks, false)
}

// Files packing opens the object store at the first eligible loose tip, not
// when scanning packed names. Only the settings error path needs this probe.
fn has_loose_tip<H: fori_core::HashKind>(ctx: &Context<'_>) -> Result<bool> {
    let found = std::cell::Cell::new(false);
    crate::effects::refs::files::<H>(ctx)?.pack_required(|_| {
        found.set(true);
        true
    })?;
    Ok(found.get())
}

fn check_tasks<H: fori_core::HashKind>(ctx: &Context<'_>, tasks: &[Task], probe: bool) -> Result<bool> {
    let cfg = &ctx.repo.config;
    let root = &ctx.repo.layout.objects_dir;
    for task in tasks {
        let due = match task {
            Task::Prefetch => false,
            Task::Graph => match graph_limit(ctx, true)? {
                Some(0) => true,
                Some(limit) => {
                    if let Err(err) = gc::check_settings(ctx) {
                        let refs = crate::effects::refs::store::<H>(ctx)?;
                        let mut page = fori_refs::RefPage::default();
                        refs.read_batch(fori_refs::Query::Prefix { prefix: b"refs/", after: None }, &mut page)?;
                        if page.rows().next().is_none() {
                            continue;
                        }
                        return Err(err);
                    }
                    graph_needed::<H>(ctx, limit)?
                }
                None => false,
            },
            Task::Expire => expire_due::<H>(ctx)?,
            Task::Rerere => crate::rerere::gc_needed::<H>(ctx)?,
            Task::Worktrees => gc::worktrees(ctx, true)?.is_some(),
            Task::Gc => gc::automatic::<H>(ctx)?.is_some(),
            // A forced condition does not consult the writer's split factor.
            Task::Geometric => {
                let limit = gc::number(ctx, "maintenance.geometric-repack.auto", 6700)?;
                if limit > 0 {
                    gc::check_settings(ctx)?;
                }
                limit < 0 || crate::repack::geometric_due::<H>(ctx, true)?.is_some()
            }
            Task::Loose => {
                let limit = i64::from(gc::number(ctx, "maintenance.loose-objects.auto", 100)?);
                let mut count = 0i64;
                limit < 0
                    || limit != 0
                        && crate::count_objects::loose_entries::<H>(root, |_, id, _| {
                            count += i64::from(id.is_some());
                            Ok(count >= limit)
                        })?
            }
            Task::Incremental => {
                gc::check_settings(ctx)?;
                if !cfg.boolean("core.multipackindex", true)? {
                    continue;
                }
                let limit = i64::from(gc::number(ctx, "maintenance.incremental-repack.auto", 10)?);
                if limit == 0 {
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
                fori_repo::RefStorage::Files => {
                    if let Err(err) = gc::check_settings(ctx) {
                        if !has_loose_tip::<H>(ctx)? {
                            continue;
                        }
                        return Err(err);
                    }
                    let objects = ctx.objects::<H>()?;
                    let files = crate::effects::refs::files::<H>(ctx)?;
                    if probe {
                        // Only the final scheduling pass diagnoses missing tips. A
                        // detached worker must run even below threshold to do so.
                        let missing = std::cell::Cell::new(false);
                        let due = files.pack_required_with(|_, id| {
                            let present = objects.contains(&id)?;
                            if !present {
                                missing.set(true);
                            }
                            Ok(present)
                        })?;
                        due || missing.get()
                    } else {
                        files.pack_required_with(|name, id| refs::pack_tip_present(&objects, name, id))?
                    }
                }
                fori_repo::RefStorage::Reftable => crate::effects::refs::tables::<H>(ctx)?.optimize_required()?,
            },
        };
        if due {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn automatic<H: fori_core::HashKind>(
    ctx: &mut Context<'_>,
    detach: bool,
    quiet: bool,
) -> Result<ExitStatus> {
    if detach {
        let flag = if quiet { "--quiet" } else { "--no-quiet" };
        return run(ctx, &["run".into(), "--auto".into(), flag.into(), "--detach".into()]);
    }
    gc::defaults(ctx)?;
    let tasks = configured(ctx, None)?;
    let run = Invocation { auto: true, quiet, child: false, companion: None, phase: Phase::Acquire };
    if run.blocked(ctx)? {
        return Ok(ExitStatus::Success);
    }
    dispatch::<H>(ctx, run, &tasks)
}

fn check_combination(tasks: &[Task]) -> Result<()> {
    if tasks.contains(&Task::Gc)
        && !(tasks.len() == 2 && tasks.contains(&Task::Graph))
        && !tasks.iter().all(|t| matches!(t, Task::Gc | Task::PackRefs | Task::Expire))
    {
        return Err(Error::unsupported("combined maintenance tasks"));
    }
    Ok(())
}

// Preflight the whole group before any companion publishes. Standalone auto
// writers that do not read settings until execution still honor a locked veto.
fn dispatch<H: fori_core::HashKind>(ctx: &mut Context<'_>, run: Invocation, tasks: &[Task]) -> Result<ExitStatus> {
    check_combination(tasks)?;
    let mut remaining = Vec::new();
    let tasks = if tasks.iter().any(|t| {
        matches!(t, Task::Incremental | Task::Graph | Task::Geometric | Task::Loose | Task::Worktrees | Task::PackRefs)
    }) && let Err(err) = gc::check_settings(ctx)
    {
        for &task in tasks {
            let child = match task {
                Task::Incremental => return Err(err),
                Task::Graph | Task::Geometric => None,
                Task::Loose => Some("loose-objects"),
                Task::Worktrees => Some("worktree-prune"),
                Task::PackRefs if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files => {
                    if !run.auto && !has_loose_tip::<H>(ctx)? {
                        // Keep the packed-only rewrite. The writer rechecks late tips.
                        remaining.push(task);
                        continue;
                    }
                    Some("pack-refs")
                }
                _ => {
                    remaining.push(task);
                    continue;
                }
            };
            // Never resample a skipped writer after a hook changes its inputs.
            if run.auto {
                if !needed::<H>(ctx, &[task])? {
                    continue;
                }
                if tasks.len() == 1 && run.acquire(ctx)?.is_none() {
                    return Ok(ExitStatus::Success);
                }
            }
            let Some(name) = child else { return Err(err) };
            let _ = report(format_args!("error: task '{name}' failed: {err}"));
            return Ok(ExitStatus::Failure);
        }
        remaining.as_slice()
    } else {
        tasks
    };
    match tasks {
        [] => Ok(ExitStatus::Success),
        [Task::Graph] => graph(ctx, run),
        [Task::Gc] => gc::maintenance(ctx, run),
        [Task::Graph, Task::Gc] | [Task::Gc, Task::Graph] => {
            let after = tasks[0] == Task::Gc;
            let companion = match graph_limit(ctx, run.auto)? {
                Some(threshold) if after || !run.auto || graph_needed::<H>(ctx, threshold)? => {
                    Some(GcTask::Graph { threshold, after })
                }
                _ => None,
            };
            gc::maintenance(ctx, Invocation { companion, ..run })
        }
        _ if tasks.contains(&Task::Gc) => {
            // Task selection is unique. Only pack-refs and expiry can join this pass.
            let mut foreground = [None; 2];
            let mut after = false;
            let mut sampled = false;
            for &task in tasks {
                if task == Task::Gc {
                    after = true;
                    continue;
                }
                if run.auto {
                    let opens_store = match task {
                        Task::Expire => match gc::number(ctx, "maintenance.reflog-expire.auto", 100)? {
                            0 => continue,
                            limit => limit > 0,
                        },
                        _ => true,
                    };
                    // Both automatic conditions use the same opened reftable stack.
                    // Only scheduling is shared; writers always reopen the current store.
                    if !after && opens_store && ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable {
                        sampled = true;
                    }
                    let defer_pack = task == Task::PackRefs
                        && foreground[0] == Some((Task::Expire, false))
                        && ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files;
                    if sampled || !after {
                        // Validate a deferred scan now, but decide only after the hook.
                        let due = check_tasks::<H>(ctx, &[task], defer_pack)?;
                        if !defer_pack && !due {
                            continue;
                        }
                    }
                }
                let index = usize::from(foreground[0].is_some());
                foreground[index] = Some((task, after));
            }
            let companion = foreground[0].map(|_| GcTask::Foreground { tasks: foreground, sampled });
            gc::maintenance(ctx, Invocation { companion, ..run })
        }
        [Task::Loose] => crate::repack::loose_objects::<H>(ctx, run),
        [Task::Rerere] => {
            if run.auto && !crate::rerere::gc_needed::<H>(ctx)? {
                return Ok(ExitStatus::Success);
            }
            crate::rerere::enabled(ctx)?;
            let Some(_lock) = run.acquire(ctx)? else { return Ok(ExitStatus::Success) };
            if run.child {
                background::release(None)?;
            }
            rerere(ctx, run.auto)
        }
        [Task::Incremental] if run.auto && !needed::<H>(ctx, tasks)? => Ok(ExitStatus::Success),
        [Task::Incremental] => crate::multi_pack_index::incremental::<H>(ctx, run),
        _ => group::<H>(ctx, run, tasks),
    }
}

pub(super) fn rerere(ctx: &mut Context<'_>, auto: bool) -> Result<ExitStatus> {
    let _task = fori_core::trace::region("maintenance", "rerere-gc");
    let mut args = vec!["gc".into()];
    if auto {
        args.push("--skip-locked".into());
    }
    fori_core::trace::builtin("rerere", &args);
    crate::rerere::run(ctx, &args)
}

// Unscheduled incremental uses GC. Scheduled runs have no implicit strategy.
fn configured(ctx: &Context<'_>, scheduled: Option<Schedule>) -> Result<Vec<Task>> {
    use Schedule::{Daily, Hourly, Weekly};
    let cfg = &ctx.repo.config;
    let string = |key: &str| {
        cfg.raw(key).map(|v| v.ok_or_else(|| Error::invalid(format!("missing value for {key}")))).transpose()
    };
    let (geometric, incremental, gc) = match string("maintenance.strategy")? {
        None => (scheduled.is_none(), false, false),
        Some(s) if s.eq_ignore_ascii_case(b"geometric") => (true, false, false),
        Some(s) if s.eq_ignore_ascii_case(b"incremental") => (false, scheduled.is_some(), scheduled.is_none()),
        Some(s) if s.eq_ignore_ascii_case(b"gc") => (false, false, true),
        Some(s) => {
            return Err(Error::invalid(format!("unknown maintenance strategy: '{}'", String::from_utf8_lossy(s))));
        }
    };
    let selected = |name: &str, default: Option<Schedule>| -> Result<bool> {
        if !cfg.boolean(&format!("maintenance.{name}.enabled"), default.is_some())? {
            return Ok(false);
        }
        let Some(request) = scheduled else { return Ok(true) };
        let frequency = string(&format!("maintenance.{name}.schedule"))?.map_or(default, schedule);
        Ok(frequency.is_some_and(|f| f <= request))
    };
    let mut tasks = Vec::new();
    for (name, task, default) in [
        ("prefetch", Task::Prefetch, incremental.then_some(Hourly)),
        ("loose-objects", Task::Loose, incremental.then_some(Daily)),
        ("incremental-repack", Task::Incremental, incremental.then_some(Daily)),
        ("geometric-repack", Task::Geometric, geometric.then_some(Daily)),
        ("gc", Task::Gc, gc.then_some(Daily)),
        ("commit-graph", Task::Graph, (geometric || incremental).then_some(Hourly)),
        ("pack-refs", Task::PackRefs, geometric.then_some(Daily).or(incremental.then_some(Weekly))),
        ("reflog-expire", Task::Expire, geometric.then_some(Weekly)),
        ("worktree-prune", Task::Worktrees, geometric.then_some(Weekly)),
        ("rerere-gc", Task::Rerere, geometric.then_some(Weekly)),
    ] {
        if selected(name, default)? {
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
        GraphTask { threshold, auto: run.auto, run: Some(run) }.write(ctx)
    } else {
        Ok(ExitStatus::Success)
    }
}

fn graph_needed<H: fori_core::HashKind>(ctx: &Context<'_>, limit: usize) -> Result<bool> {
    let _probe = fori_core::trace::region("maintenance check", "commit-graph");
    let shallow = ctx.repo.layout.common_dir.join("shallow");
    if limit == 0 || !shallow.try_exists().map_err(|e| Error::io("stat", &shallow, e))? {
        return commit_graph::needed::<H>(ctx, limit);
    }
    // The graph writer skips shallow stores, but is-needed still counts
    // distinct commits through the declared roots, not their missing parents.
    let store = ctx.objects::<H>()?;
    let refs = crate::revision::refs::<H>(&ctx.repo.layout)?;
    let mut tips = Vec::new();
    commit_graph::referenced(&store, refs.as_ref(), &mut tips, commit_graph::Tips::Condition)?;
    let mut history = crate::ranges::history(ctx, &store)?;
    let mut walk = history.walk(&tips, Default::default())?;
    for _ in 0..limit {
        if walk.next().transpose()?.is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn graph_limit(ctx: &Context<'_>, auto: bool) -> Result<Option<usize>> {
    let threshold = if auto {
        let limit = gc::number(ctx, "maintenance.commit-graph.auto", 100)?;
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
    // Manual and forced automatic writes both have a zero threshold.
    pub(super) auto: bool,
    // Combined tasks already hold maintenance.lock during foreground work.
    pub(super) run: Option<Invocation>,
}

impl GraphTask {
    // Without a graph plan, evaluate the same condition as is-needed.
    pub(super) fn begin(&self, ctx: &Context<'_>, new_commits: Option<usize>) -> Result<Option<Permit>> {
        let due = match new_commits {
            Some(count) => count >= self.threshold,
            None if self.threshold == 0 => true,
            None => match ctx.repo.layout.format {
                fori_core::Format::Sha1 => graph_needed::<fori_core::Sha1>(ctx, self.threshold)?,
                fori_core::Format::Sha256 => graph_needed::<fori_core::Sha256>(ctx, self.threshold)?,
            },
        };
        if !due {
            return Ok(None);
        }
        let Some(run) = self.run else { return Ok(Some(Permit::default())) };
        let Some(permit) = run.acquire(ctx)? else { return Ok(None) };
        if run.child {
            background::release(None)?;
        }
        Ok(Some(permit))
    }

    pub(super) fn write(self, ctx: &Context<'_>) -> Result<ExitStatus> {
        // Git schedules the task even when the writer will not produce a graph.
        let shallow = ctx.repo.layout.common_dir.join("shallow");
        if !ctx.repo.config.boolean("core.commitgraph", true)?
            || shallow.try_exists().map_err(|e| Error::io("stat", &shallow, e))?
        {
            let Some(_permit) = self.begin(ctx, None)? else { return Ok(ExitStatus::Success) };
            let _task = fori_core::trace::region("maintenance", "commit-graph");
            return Ok(ExitStatus::Success);
        }
        match commit_graph::maintain(ctx, self) {
            Err(err) if matches!(err.reason(), Reason::Locked(_)) => {
                let _ = report(format_args!("error: failed to write commit-graph: {err}"));
                Ok(ExitStatus::Failure)
            }
            result => result,
        }
    }
}

fn expire_due<H: fori_core::HashKind>(ctx: &Context<'_>) -> Result<bool> {
    let limit = gc::number(ctx, "maintenance.reflog-expire.auto", 100)?;
    if limit <= 0 {
        return Ok(limit < 0);
    }
    let store = crate::effects::refs::store::<H>(ctx)?;
    reflog::expire::Policy::new(ctx, [None, None])?.due(ctx, store.as_ref(), i64::from(limit))
}

pub(super) fn pack_refs(ctx: &mut Context<'_>, auto: bool, task: Option<&str>) -> Result<ExitStatus> {
    let mut args = vec!["--all".into(), "--prune".into()];
    if auto {
        args.push("--auto".into());
    }
    fori_core::trace::builtin("pack-refs", &args);
    // Maintenance reports a failed foreground task, not the child builtin's fatal status.
    match (task, refs::pack_maintenance(ctx, &args)) {
        (Some(name), Err(err)) if !matches!(err.reason(), Reason::Unsupported(_)) => {
            let _ = report(format_args!("error: task '{name}' failed: {err}"));
            Ok(ExitStatus::Failure)
        }
        (_, result) => result,
    }
}

fn pack_refs_task(ctx: &mut Context<'_>, auto: bool) -> Result<ExitStatus> {
    let _task = fori_core::trace::region("maintenance foreground", "pack-refs");
    pack_refs(ctx, auto, Some("pack-refs"))
}

pub(super) fn protected_logs(ctx: &Context<'_>) -> Result<bool> {
    Ok(crate::prune::incomplete_history(ctx)? || crate::prune::sequencing(ctx)?)
}

fn check_expiry<H: fori_core::HashKind>(ctx: &mut Context<'_>, run: Invocation) -> Result<ExitStatus> {
    if run.companion.is_some() && protected_logs(ctx)? {
        return Err(Error::unsupported("reflog expiry with incomplete gc roots"));
    }
    ctx.repo.layout.check_ref_writer()?;
    reflog::check_expiry::<H>(ctx)
}

pub(super) fn expire_logs(ctx: &mut Context<'_>) -> Result<ExitStatus> {
    let args = ["expire".into(), "--all".into()];
    fori_core::trace::builtin("reflog", &args);
    reflog::run(ctx, &args)
}

fn expire_task(ctx: &mut Context<'_>, run: Invocation) -> Result<ExitStatus> {
    run.check_log_roots(ctx)?;
    let _task = fori_core::trace::region("maintenance foreground", "reflog-expire");
    let status = expire_logs(ctx)?;
    if status != ExitStatus::Success {
        let _ = report(format_args!("error: task 'reflog-expire' failed"));
    }
    Ok(status)
}

pub(super) fn group<H: fori_core::HashKind>(
    ctx: &mut Context<'_>,
    run: Invocation,
    tasks: &[Task],
) -> Result<ExitStatus> {
    let worktrees_only = run.auto && tasks == [Task::Worktrees];
    if !worktrees_only {
        preflight_refs::<H>(ctx)?;
    }
    let cleanup = tasks.contains(&Task::Rerere) && (!run.auto || crate::rerere::gc_needed::<H>(ctx)?);
    if cleanup {
        crate::rerere::enabled(ctx)?;
    }
    let worktrees = if tasks.contains(&Task::Worktrees) { gc::worktrees(ctx, run.auto)? } else { None };
    let expire = tasks.contains(&Task::Expire) && (!run.auto || expire_due::<H>(ctx)?);
    if expire {
        let status = check_expiry::<H>(ctx, run)?;
        if status != ExitStatus::Success {
            return Ok(status);
        }
    }
    let loose = tasks.contains(&Task::Loose) && (!run.auto || needed::<H>(ctx, &[Task::Loose])?);
    let incremental = tasks.contains(&Task::Incremental) && (!run.auto || needed::<H>(ctx, &[Task::Incremental])?);
    // Run each standalone planner up to its lock boundary before any foreground writes.
    let check = Invocation { phase: Phase::Check, child: false, ..run };
    if loose {
        crate::repack::loose_objects::<H>(ctx, check)?;
    }
    if incremental && ctx.repo.config.boolean("core.multipackindex", true)? {
        let lock = ctx.repo.layout.objects_dir.join("pack/multi-pack-index.lock");
        if Stamp::get(&lock)?.is_some() {
            return Err(Reason::Locked(lock).into());
        }
        crate::multi_pack_index::incremental::<H>(ctx, check)?;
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
    let remote_prefetch = !run.auto
        && tasks.contains(&Task::Prefetch)
        && crate::transfer::config::ordered_names(&ctx.repo.config).next().is_some();
    if remote_prefetch
        && let Some(threshold) = graph
        && ctx.repo.config.boolean("core.commitgraph", true)?
    {
        // Validate the current graph without publishing. Fetch can add tips,
        // so the real write must plan again rather than reuse this layer.
        let info = ctx.repo.layout.objects_dir.join("info");
        let single = info.join("commit-graph");
        if Stamp::get(&info.join("commit-graphs/commit-graph-chain.lock"))?.is_some()
            || (Stamp::get(&single)?.is_some()
                && (Stamp::get(&single.with_extension("lock"))?.is_some() || commit_graph::marked(&single)))
        {
            return Err(Error::invalid("commit-graph locked"));
        }
        let status = GraphTask { threshold, auto: run.auto, run: Some(check) }.write(ctx)?;
        if status != ExitStatus::Success {
            return Ok(status);
        }
    }
    // A prior foreground task's hook can change loose tips before Git counts them.
    let defer_pack = run.auto
        && expire
        && tasks.contains(&Task::PackRefs)
        && ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files
        && tasks.iter().take_while(|t| **t != Task::PackRefs).any(|t| *t == Task::Expire);
    // Falling back from idle GC can bring an already sampled task. Counting
    // twice would repeat diagnostics for each missing tip.
    let sampled_pack = ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files
        && matches!(run.companion, Some(GcTask::Foreground { tasks, .. })
            if tasks[0] == Some((Task::PackRefs, false)));
    let pack_refs = tasks.contains(&Task::PackRefs)
        && (!run.auto
            || sampled_pack
            || check_tasks::<H>(ctx, &[Task::PackRefs], defer_pack || matches!(run.phase, Phase::Check))?);
    if run.auto && !pack_refs && !loose && !incremental && packs.is_none() && !expire && !cleanup && worktrees.is_none()
    {
        if graph.is_none() {
            return Ok(ExitStatus::Success);
        }
        let hooks = fori_repo::Hooks::new(&ctx.repo)?;
        if (hooks.find("pre-auto-gc").is_some() || hooks.configured("pre-auto-gc")?.next().is_some())
            && !needed::<H>(ctx, &[Task::Graph])?
        {
            return Ok(ExitStatus::Success);
        }
    }
    let Some(permit) = run.acquire(ctx)? else { return Ok(ExitStatus::Success) };
    let changed = |err: Error| match err.reason() {
        Reason::Unsupported(_) => Error::invalid("pack layout changed during maintenance"),
        _ => err,
    };
    for task in tasks {
        let status = match task {
            Task::PackRefs => {
                let due = if defer_pack { needed::<H>(ctx, &[*task]).map_err(changed)? } else { pack_refs };
                if !due {
                    continue;
                }
                permit.check()?;
                pack_refs_task(ctx, run.auto)?
            }
            Task::Expire if expire => expire_task(ctx, run)?,
            _ => continue,
        };
        if status != ExitStatus::Success {
            return Ok(ExitStatus::Failure);
        }
        permit.check()?;
    }
    if run.child {
        // An automatic prune may only have seen debris before the scheduling hook.
        // Report a broken store to the parent before acknowledging any real removal.
        if worktrees_only && gc::worktrees(ctx, false)?.is_some() {
            preflight_refs::<H>(ctx)?;
        }
        background::release(None)?;
    }
    let grouped = Invocation { phase: Phase::Grouped, child: false, ..run };
    let mut refresh = false;
    let mut result = ExitStatus::Success;
    for task in tasks {
        permit.check()?;
        match task {
            Task::Prefetch if !run.auto => {
                let _task = fori_core::trace::region("maintenance", "prefetch");
                if remote_prefetch {
                    let mut args = [
                        "--all",
                        "--prefetch",
                        "--prune",
                        "--no-tags",
                        "--no-write-fetch-head",
                        "--no-recurse-submodules",
                        "--no-auto-maintenance",
                    ]
                    .map(OsString::from)
                    .to_vec();
                    if run.quiet {
                        args.push("--quiet".into());
                    }
                    match crate::fetch::run(ctx, &args) {
                        Ok(ExitStatus::Success) => (),
                        // No transfer started. Independent local tasks can still run.
                        Err(err)
                            if matches!(err.reason(), Reason::Invalid(text) if text == crate::transfer::INITIAL_CONTACT)
                                && !err.is_ref_published() =>
                        {
                            report(format_args!(
                                "fatal: {err}\nerror: failed to prefetch remotes\nerror: task 'prefetch' failed"
                            ))?;
                            result = ExitStatus::Failure;
                        }
                        Err(err) => return Err(err),
                        Ok(_) => return Ok(ExitStatus::Failure),
                    }
                }
            }
            Task::Loose if loose => {
                let status = crate::repack::loose_objects::<H>(ctx, grouped).map_err(changed)?;
                if status != ExitStatus::Success {
                    return Ok(status);
                }
                refresh = true;
            }
            Task::Incremental if incremental => {
                match crate::multi_pack_index::incremental::<H>(ctx, grouped).map_err(changed)? {
                    ExitStatus::Success => refresh = true,
                    // No packs to index is a task failure, not a failed publication.
                    ExitStatus::Failure if tasks.ends_with(&[Task::Incremental, Task::Graph]) => {
                        result = ExitStatus::Failure;
                    }
                    status => return Ok(status),
                }
            }
            Task::Worktrees if !run.auto || worktrees.is_some() => {
                let _task = fori_core::trace::region("maintenance", "worktree-prune");
                // Debris can trigger the hook without having a ref store. Recheck
                // for real work under the lock and validate stores before removal.
                let expiry = if run.auto { gc::worktrees(ctx, false)? } else { worktrees };
                if let Some(expiry) = expiry {
                    if worktrees_only {
                        preflight_refs::<H>(ctx)?;
                    }
                    let status = gc::prune_worktrees(ctx, expiry)?;
                    if status != ExitStatus::Success {
                        return Ok(status);
                    }
                }
            }
            Task::Rerere if cleanup => {
                let status = rerere(ctx, run.auto)?;
                if status != ExitStatus::Success {
                    return Ok(status);
                }
            }
            Task::Geometric => {
                if refresh && packs.is_some() {
                    packs = crate::repack::geometric_task::<H>(ctx, run.auto, false).map_err(changed)?;
                }
                if let Some(prepared) = packs.take() {
                    let _task = fori_core::trace::region("maintenance", "geometric-repack");
                    let status = prepared.run(ctx, None).map_err(changed)?;
                    if status != ExitStatus::Success {
                        return Ok(status);
                    }
                }
            }
            Task::Graph => {
                if let Some(threshold) = graph {
                    let status = GraphTask { threshold, auto: run.auto, run: None }.write(ctx).map_err(|e| {
                        if remote_prefetch && matches!(e.reason(), Reason::Unsupported(_)) {
                            commit_graph::changed_graph()
                        } else {
                            e
                        }
                    })?;
                    if status != ExitStatus::Success {
                        return Ok(status);
                    }
                }
            }
            _ => (),
        }
    }
    permit.check()?;
    Ok(result)
}

#[derive(Clone, Copy)]
enum Phase {
    Acquire,
    Watched,
    Check,
    Grouped,
}

#[derive(Default)]
pub(super) struct Permit {
    held: Option<(fori_core::ClosedLock, Stamp)>,
}

impl Permit {
    pub(super) fn check(&self) -> Result<()> {
        if let Some((lock, stamp)) = &self.held
            && !stamp.matches(lock.path())
        {
            return Err(Error::invalid("maintenance lock changed"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum GcTask {
    Graph { threshold: usize, after: bool },
    Foreground { tasks: [Option<(Task, bool)>; 2], sampled: bool },
}

#[derive(Clone, Copy)]
pub(super) struct Invocation {
    phase: Phase,
    pub(super) auto: bool,
    pub(super) quiet: bool,
    pub(super) child: bool,
    pub(super) companion: Option<GcTask>,
}
impl Invocation {
    // Only an unsampled task following GC still has a pending scheduling decision.
    pub(super) fn plans_expiry<H: fori_core::HashKind>(self, ctx: &Context<'_>) -> Result<bool> {
        let Some(GcTask::Foreground { tasks, sampled }) = self.companion else { return Ok(false) };
        if self.auto && !sampled && tasks.contains(&Some((Task::Expire, true))) {
            return expire_due::<H>(ctx);
        }
        Ok(self.expires_with_gc())
    }

    pub(super) fn foreground_with_gc<H: fori_core::HashKind>(
        &mut self,
        ctx: &mut Context<'_>,
        after: bool,
        permit: &Permit,
    ) -> Result<ExitStatus> {
        let Some(GcTask::Foreground { mut tasks, sampled }) = self.companion else { return Ok(ExitStatus::Success) };
        // An earlier writer may have packed refs or expired logs. Resample against the new store.
        let changed = |err: Error| match err.reason() {
            Reason::Unsupported(_) => Error::invalid("ref storage changed during maintenance"),
            _ => err,
        };
        if self.auto && after && !sampled {
            for slot in &mut tasks {
                if let Some((task, true)) = *slot
                    && !needed::<H>(ctx, &[task]).map_err(changed)?
                {
                    *slot = None;
                }
            }
            self.companion = Some(GcTask::Foreground { tasks, sampled });
        }
        for (task, phase) in tasks.into_iter().flatten() {
            if phase != after {
                continue;
            }
            permit.check()?;
            if self.auto && !after && !sampled && task == Task::PackRefs && tasks[0] == Some((Task::Expire, false)) {
                if !needed::<H>(ctx, &[task]).map_err(changed)? {
                    continue;
                }
                permit.check()?;
            }
            let status = match task {
                Task::PackRefs => pack_refs_task(ctx, self.auto),
                Task::Expire => expire_task(ctx, *self),
                _ => Err(Error::invalid("invalid foreground gc task")),
            }
            .map_err(changed)?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
        }
        Ok(ExitStatus::Success)
    }

    pub(super) fn expires_with_gc(self) -> bool {
        matches!(self.companion, Some(GcTask::Foreground { tasks, .. }) if tasks.iter().flatten().any(|(t, _)| *t == Task::Expire))
    }

    pub(super) fn check_log_roots(self, ctx: &Context<'_>) -> Result<()> {
        if self.expires_with_gc() && protected_logs(ctx)? {
            return Err(Error::invalid("gc roots changed before reflog expiry"));
        }
        Ok(())
    }

    // Validate companion writers before foreground GC publishes refs or logs.
    pub(super) fn check_companion<H: fori_core::HashKind>(self, ctx: &mut Context<'_>) -> Result<ExitStatus> {
        if self.expires_with_gc() {
            return check_expiry::<H>(ctx, self);
        }
        let Some(GcTask::Graph { threshold, .. }) = self.companion else { return Ok(ExitStatus::Success) };
        let check = Self { phase: Phase::Check, child: false, ..self };
        GraphTask { threshold, auto: self.auto, run: Some(check) }.write(ctx)
    }

    // Git checks the outer lock before opening task stores. Only short-circuit
    // a definite obstruction here; absence never replaces exclusive acquisition.
    fn blocked(self, ctx: &Context<'_>) -> Result<bool> {
        let dir = &ctx.repo.layout.objects_dir;
        let lock = dir.join("maintenance.lock");
        match lock.symlink_metadata() {
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if dir.try_exists().map_err(|e| Error::io("stat", dir, e))? {
                    return Ok(false);
                }
            }
            Err(e) => return Err(Error::io("stat", lock, e)),
        }
        self.warn_skip(ctx)?;
        Ok(true)
    }

    fn warn_skip(self, ctx: &Context<'_>) -> Result<()> {
        if !self.auto && !self.quiet {
            let path = ctx.repo.layout.objects_dir.join("maintenance");
            report(format_args!("warning: lock file '{}' exists, skipping maintenance", path.display()))?;
        }
        Ok(())
    }

    pub(super) fn acquire(self, ctx: &Context<'_>) -> Result<Option<Permit>> {
        match self.phase {
            Phase::Check => return Ok(None),
            Phase::Grouped => return Ok(Some(Permit::default())),
            Phase::Acquire | Phase::Watched => (),
        }
        if self.auto {
            let hooks = fori_repo::Hooks::new(&ctx.repo)?;
            drop(hooks.configured("pre-auto-gc")?);
        }
        let path = ctx.repo.layout.objects_dir.join("maintenance");
        match Lock::take(&path, FileMode::Normal).and_then(|lock| {
            let confirmed = if matches!(self.phase, Phase::Watched) { background::confirm(&lock) } else { Ok(()) };
            // Seal even on a failed handshake: the changed file may belong to a peer.
            let closed = lock.close_empty_sealed();
            confirmed?;
            closed
        }) {
            Ok((lock, meta)) => {
                let permit = Permit { held: Some((lock, Stamp::from_metadata(&meta))) };
                permit.check()?;
                if self.auto {
                    let outcome = ctx.hook(Hook::PreAutoGc)?;
                    permit.check()?;
                    if outcome == Outcome::Veto {
                        return Ok(None);
                    }
                }
                Ok(Some(permit))
            }
            Err(err) if matches!(err.reason(), Reason::Locked(_)) => {
                self.warn_skip(ctx)?;
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }
}
