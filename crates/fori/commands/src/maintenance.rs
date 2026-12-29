//! Maintenance tasks share a lock in the primary object directory.
use crate::{Context, ExitStatus, commit_graph};
use fori_core::{Error, FileMode, Lock, Reason, Result};
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some((action, rest)) = args.split_first() else { return Ok(ExitStatus::Usage) };
    if action != "run" {
        return Err(Error::unsupported("maintenance subcommand"));
    }
    let mut auto = false;
    let mut quiet = true;
    let mut graph = false;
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
            b"--no-detach" => continue,
            b"--" if args.len() == 0 => break,
            b"--task" => args.next().map(|s| s.as_bytes()),
            raw => raw.strip_prefix(b"--task="),
        };
        if !task.is_some_and(|t| t.eq_ignore_ascii_case(b"commit-graph")) {
            return Err(Error::unsupported("maintenance task or option"));
        }
        if graph {
            return Ok(ExitStatus::Usage);
        }
        graph = true;
    }
    if !graph {
        return Err(Error::unsupported("maintenance strategy"));
    }
    graph_task(ctx, auto, quiet)
}

pub(super) fn graph_task(ctx: &Context<'_>, auto: bool, quiet: bool) -> Result<ExitStatus> {
    let threshold = if auto {
        let limit = ctx.repo.config.integer("maintenance.commit-graph.auto", 100)?;
        if limit == 0 {
            return Ok(ExitStatus::Success);
        }
        usize::try_from(limit.max(0)).map_err(|_| Error::invalid("invalid graph threshold"))?
    } else {
        0
    };
    commit_graph::maintain(ctx, GraphTask { threshold, auto, quiet })
}

pub(super) struct GraphTask {
    threshold: usize,
    auto: bool,
    quiet: bool,
}
impl GraphTask {
    // The graph builder counts the newly discovered commits before it
    // absorbs older layers. Only serialize publication, not discovery.
    pub(super) fn acquire(&self, ctx: &Context<'_>, new: usize) -> Result<Option<Lock>> {
        if new < self.threshold {
            return Ok(None);
        }
        if self.auto {
            let hooks = fori_repo::Hooks::new(&ctx.repo)?;
            if hooks.find("pre-auto-gc").is_some() || hooks.configured("pre-auto-gc")?.next().is_some() {
                return Err(Error::unsupported("pre-auto-gc hook"));
            }
        }
        let path = ctx.repo.layout.objects_dir.join("maintenance");
        match Lock::take(&path, FileMode::Normal) {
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
