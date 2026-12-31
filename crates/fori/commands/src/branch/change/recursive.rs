//! Validate the entire incoming gitlink tree before preparing any reference.
use super::{
    Context, Error, ExitStatus, Follow, HashKind, Options, RefName, Result, Target, in_use, refs, revision, tracking,
};
use crate::{stage, submodule::children};
use fori_core::{Id, ObjectKind};
use fori_repo::Repository;
use std::path::PathBuf;

pub(super) struct Child<H: HashKind> {
    repo: Repository,
    cwd: PathBuf,
    target: Id<H>,
    old: Option<Id<H>>,
    tracking: Option<tracking::Tracking>,
}

pub(super) fn plan<H: HashKind>(
    ctx: &Context<'_>,
    id: Id<H>,
    opts: &Options<'_>,
    short: &[u8],
    upstream: Option<&[u8]>,
    children: &mut Vec<Child<H>>,
    depth: usize,
) -> Result<()> {
    if depth >= 32 {
        return Err(Error::unsupported("deep recursive branch creation"));
    }
    let objects = ctx.objects::<H>()?;
    let tree = revision::tree(&objects, id, &mut Vec::new())?;
    let mut active = children::Children::default();
    active.incoming(ctx, &objects, tree)?;
    fori_diff::tree_to_tree(&stage::Store(&objects), None, Some(tree), |change| {
        let Some(item) = change.after.filter(|i| i.mode == 0o160000) else { return Ok(()) };
        if !active.contains(change.path) {
            return Ok(());
        }
        let path = String::from_utf8_lossy(change.path);
        let mut sink = std::io::sink();
        let child = active
            .open(ctx, change.path, &mut sink)?
            .ok_or_else(|| Error::invalid(format!("submodule '{path}': unable to find submodule")))?;
        if children.len() + depth >= 32 || children.iter().any(|c| c.repo.layout.git_dir == child.repo.layout.git_dir) {
            return Err(Error::unsupported("large or overlapping branch propagation"));
        }
        if child.repo.layout.common_dir != child.repo.layout.git_dir {
            return Err(Error::unsupported("shared submodule branch storage"));
        }
        child.storage()?;
        let store = refs::store::<H>(&child)?;
        let full = super::branch_name(&child, short)?;
        let name = RefName::new(&full)?;
        let old = match store.read(name)? {
            Some(Target::Symbolic(_)) => return Err(Error::unsupported("symbolic submodule branch")),
            Some(Target::Direct(id, _)) => Some(id),
            None => None,
        };
        if old.is_some() && !opts.force {
            return Err(Error::invalid(format!(
                "submodule '{path}': fatal: a branch named '{}' already exists",
                String::from_utf8_lossy(short)
            )));
        }
        if in_use(&child, &*store, &full)?.is_some() || child.objects::<H>()?.header(&item.id)?.0 != ObjectKind::Commit
        {
            return Err(Error::invalid(format!("submodule '{path}': invalid branch target or occupied branch")));
        }
        // The start name is only a tracking hint in a child. The gitlink,
        // not a similarly named child branch, always supplies the target.
        let tracking = match upstream {
            Some(full) => tracking::resolved(&child.repo.config, short, full, opts.track, Some(full))?,
            None => None,
        };
        if tracking.as_ref().is_some_and(|plan| plan.warning(&child.repo.config).is_none()) {
            let dir = &child.repo.layout.common_dir;
            child.repo.config.integer("core.configlocktimeout", 1000)?;
            if !dir.join("config").symlink_metadata().is_ok_and(|m| m.is_file())
                || !dir.join("config.lock").symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                return Err(Error::invalid(format!("submodule '{path}': cannot update tracking configuration")));
            }
        }
        let _ = child.repo.config.reflog_ident()?;
        refs::log_policy(&child)?;
        plan(&child, item.id, opts, short, upstream, children, depth + 1)?;
        children.push(Child { repo: child.repo, cwd: child.cwd, target: item.id, old, tracking });
        Ok(())
    })
}

// A refusal while preparing a later child aborts all earlier lock holders.
pub(super) fn publish<H: HashKind>(
    children: &mut Vec<Child<H>>,
    name: RefName<'_>,
    log: bool,
    overrides: &[std::ffi::OsString],
    parents: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let Some(mut entry) = children.pop() else { return Ok(()) };
    if Repository::resolve_child_git_dir(&entry.cwd)?.as_ref() != Some(&entry.repo.layout.git_dir) {
        return Err(Error::invalid("submodule changed during branch creation"));
    }
    let mut sink = std::io::sink();
    let child = children::context(entry.repo, entry.cwd.clone(), overrides, &mut sink);
    let store = refs::store::<H>(&child)?;
    let action = if entry.old.is_some() { "Reset to" } else { "Created from" };
    let message = format!("branch: {action} {}", entry.target);
    let edit = fori_refs::Edit {
        name,
        change: fori_refs::Change::Set(entry.target),
        expected: entry.old.map_or(fori_refs::Expected::Missing, fori_refs::Expected::Direct),
        follow: Follow::NoDeref,
        message: message.as_bytes(),
    };
    let check = || {
        if Repository::resolve_child_git_dir(&child.cwd)?.as_ref() != Some(&child.repo.layout.git_dir) {
            return Err(Error::invalid("submodule changed during branch creation"));
        }
        if in_use(&child, &*store, name.as_bytes())?.is_some() {
            return Err(Error::invalid("submodule branch became occupied during creation"));
        }
        if let Some(plan) = &entry.tracking {
            let short = name.as_bytes().strip_prefix(b"refs/heads/").ok_or_else(|| Error::invalid("invalid branch"))?;
            plan.check_source(&child, short, true)?;
        }
        Ok(())
    };
    refs::publish_with(&child, &*store, &[edit], log, || {
        check()?;
        // A later preparation can block or run hooks. Recheck every earlier
        // repository while all locks are held, before the first commit.
        if children.is_empty() {
            return parents();
        }
        publish(children, name, log, overrides, &mut || {
            check()?;
            parents()
        })
    })?;
    entry.repo = child.repo;
    children.push(entry);
    Ok(())
}

pub(super) fn finish<H: HashKind>(
    ctx: &mut Context<'_>,
    entries: Vec<Child<H>>,
    short: &[u8],
    quiet: bool,
) -> Result<ExitStatus> {
    for entry in entries {
        let path = entry.cwd.strip_prefix(ctx.root()?).map_err(|_| Error::invalid("unexpected submodule path"))?;
        let prefix = format!("submodule '{}': ", path.display());
        let mut tracking = entry.tracking;
        if let Some(warning) = tracking.as_ref().and_then(|plan| plan.warning(&entry.repo.config)) {
            ctx.line(format!("{prefix}{warning}").as_bytes())?;
            tracking = None;
        }
        if !quiet {
            ctx.line(format!("{prefix}creating branch '{}'", String::from_utf8_lossy(short)).as_bytes())?;
        }
        if let Some(tracking) = tracking {
            let mut out = Vec::new();
            let mut child = children::context(entry.repo, entry.cwd, &ctx.overrides, &mut out);
            let status = tracking.install_branch(&mut child, short, quiet)?;
            for line in out.split_inclusive(|b| *b == b'\n') {
                ctx.out
                    .write_all(prefix.as_bytes())
                    .and_then(|()| ctx.out.write_all(line))
                    .map_err(crate::output_error)?;
            }
            if status != ExitStatus::Success {
                return Ok(status);
            }
        }
    }
    Ok(ExitStatus::Success)
}
