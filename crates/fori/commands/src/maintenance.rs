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
    PackRefs,
    Expire,
    Gc,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some((action, rest)) = args.split_first() else { return Ok(ExitStatus::Usage) };
    if action == "register" || action == "unregister" {
        return register::run(ctx, rest, action == "unregister");
    }
    if action != "run" {
        return Err(Error::unsupported("maintenance subcommand"));
    }
    let (child, rest) = background::enter(rest)?;
    let mut detach = false;
    let mut auto = false;
    let mut quiet = true;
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
            b"--quiet" => {
                quiet = true;
                continue;
            }
            b"--no-quiet" => {
                quiet = false;
                continue;
            }
            b"--detach" | b"--no-detach" => {
                detach = arg == "--detach";
                continue;
            }
            b"--" if args.len() == 0 => break,
            b"--task" => args.next().map(|s| s.as_bytes()),
            raw => raw.strip_prefix(b"--task="),
        };
        let task = match task {
            Some(t) if t.eq_ignore_ascii_case(b"commit-graph") => Task::Graph,
            Some(t) if t.eq_ignore_ascii_case(b"pack-refs") => Task::PackRefs,
            Some(t) if t.eq_ignore_ascii_case(b"reflog-expire") => Task::Expire,
            Some(t) if t.eq_ignore_ascii_case(b"gc") => Task::Gc,
            _ => return Err(Error::unsupported("maintenance task or option")),
        };
        if tasks.contains(&task) {
            return Ok(ExitStatus::Usage);
        }
        tasks.push(task);
    }
    if detach && !child && matches!(tasks.as_slice(), [Task::Graph | Task::Gc]) {
        return background::spawn(ctx, "maintenance", rest);
    }
    let run = Invocation { auto, quiet, child };
    match tasks.as_slice() {
        [Task::Graph] => graph(ctx, run),
        [Task::Gc] => gc::maintenance(ctx, run),
        [] => Err(Error::unsupported("maintenance strategy")),
        _ if tasks.iter().all(|t| matches!(t, Task::PackRefs | Task::Expire)) => {
            if auto {
                return Err(Error::unsupported("automatic reference maintenance"));
            }
            match ctx.repo.layout.format {
                fori_core::Format::Sha1 => preflight_refs::<fori_core::Sha1>(ctx)?,
                fori_core::Format::Sha256 => preflight_refs::<fori_core::Sha256>(ctx)?,
            }
            if tasks.contains(&Task::Expire) {
                let status = reflog::run(ctx, &["expire".into(), "--all".into(), "--dry-run".into()])?;
                if status != ExitStatus::Success {
                    return Ok(status);
                }
            }
            let Some(_lock) = run.acquire(ctx)? else { return Ok(ExitStatus::Success) };
            for task in tasks {
                let status = if task == Task::PackRefs {
                    refs::pack(ctx, &["--all".into(), "--prune".into()])?
                } else {
                    reflog::run(ctx, &["expire".into(), "--all".into()])?
                };
                if status != ExitStatus::Success {
                    return Ok(ExitStatus::Failure);
                }
            }
            Ok(ExitStatus::Success)
        }
        _ => Err(Error::unsupported("combined maintenance tasks")),
    }
}

pub(super) fn preflight_refs<H: fori_core::HashKind>(ctx: &Context<'_>) -> Result<()> {
    crate::effects::refs::store::<H>(ctx)?;
    refs::verify_stores::<H>(ctx, false)
}

pub(super) fn after_commit(ctx: &Context<'_>) -> Result<ExitStatus> {
    let cfg = &ctx.repo.config;
    if cfg.boolean("maintenance.autodetach", cfg.boolean("gc.autodetach", true)?)? {
        return background::spawn(
            ctx,
            "maintenance",
            &["--auto".into(), "--quiet".into(), "--task=commit-graph".into(), "--detach".into()],
        );
    }
    graph(ctx, Invocation { auto: true, quiet: true, child: false })
}

fn graph(ctx: &Context<'_>, run: Invocation) -> Result<ExitStatus> {
    let threshold = if run.auto {
        let limit = ctx.repo.config.integer("maintenance.commit-graph.auto", 100)?;
        if limit == 0 {
            return Ok(ExitStatus::Success);
        }
        usize::try_from(limit.max(0)).map_err(|_| Error::invalid("invalid graph threshold"))?
    } else {
        0
    };
    commit_graph::maintain(ctx, GraphTask { threshold, run })
}

pub(super) struct GraphTask {
    threshold: usize,
    run: Invocation,
}
impl GraphTask {
    // The graph builder counts the newly discovered commits before it
    // absorbs older layers. Only serialize publication, not discovery.
    pub(super) fn acquire(&self, ctx: &Context<'_>, new: usize) -> Result<Option<Lock>> {
        if new < self.threshold {
            return Ok(None);
        }
        let lock = self.run.acquire(ctx)?;
        if lock.is_some() && self.run.child {
            background::release(None)?;
        }
        Ok(lock)
    }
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
