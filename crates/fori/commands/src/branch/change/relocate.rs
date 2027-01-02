use super::{
    Options, config, expand_name, in_use,
    protected::{Protected, Reset},
    refs, with_advice,
};
use crate::{Context, ExitStatus, worktree::stable_registrations};
use fori_core::{Error, HashKind, Result};
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore, Target};

pub(super) fn run<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, opts: &Options<'_>) -> Result<ExitStatus> {
    let head = store.resolve(RefName::new(b"HEAD")?)?;
    let (from, to) = match opts.names.as_slice() {
        [to] => {
            let verb = if opts.copy { "copy" } else { "rename" };
            (
                head.name
                    .strip_prefix(b"refs/heads/")
                    .ok_or_else(|| Error::invalid(format!("cannot {verb} the current branch while not on any")))?,
                *to,
            )
        }
        [from, to] => (*from, *to),
        _ => return Ok(ExitStatus::Usage),
    };
    // Porcelain rejects these names for creation, but a direct ref written
    // by plumbing must still be repairable. Validate the full ref below.
    let mut settings = None;
    let old = expand_name(ctx, store, from, &mut settings, false)?.unwrap_or_default();
    let invalid = || {
        let error = Error::invalid(format!("invalid branch name: '{}'", String::from_utf8_lossy(from)));
        super::syntax_error(ctx, error)
    };
    let Ok(src) = RefName::new(&old) else { return invalid() };
    let misnamed = from.starts_with(b"-") || old == b"refs/heads/HEAD";
    let source = store.read(src)?;
    let missing = match source {
        Some(Target::Symbolic(_)) => store.resolve(src)?.id.is_none(),
        _ => source.is_none(),
    };
    if missing {
        if misnamed {
            return invalid();
        }
        if head.name != old && in_use(ctx, store, &old)?.is_none() {
            return Err(Error::invalid(format!("no branch named '{}'", String::from_utf8_lossy(from))));
        }
        if opts.copy {
            return Err(Error::invalid(format!("no commit on branch '{}' yet", String::from_utf8_lossy(from))));
        }
    }
    let expanded = expand_name(ctx, store, to, &mut settings, false)?.unwrap_or_default();
    let new = with_advice(ctx, crate::refs::checked_branch(to, expanded))?;
    let dest = RefName::new(&new)?;
    if from == to && old != new {
        return Err(Error::invalid("branch selection changed during relocation"));
    }
    let old_short = &old[b"refs/heads/".len()..];
    let new_short = &new[b"refs/heads/".len()..];
    let destination = if old == new { &source } else { &store.read(dest)? };
    let chain = match destination {
        Some(first @ Target::Symbolic(_)) if from != to => Some(Reset::follow(store, dest, first.clone(), false)?),
        _ => None,
    };
    // Only identical operands bypass Git's existing-destination check, not aliases.
    let expected = match destination {
        None => Expected::Missing,
        // A forced relocation or a dangling destination replaces the link
        // itself, conditional on its exact target, never its referent.
        Some(Target::Symbolic(target)) if opts.force || from == to || chain.as_ref().is_some_and(Reset::dangling) => {
            Expected::Symbolic(RefName::new(target)?)
        }
        Some(_) if from != to && !opts.force => {
            return Err(Error::invalid(format!(
                "a branch named '{}' already exists",
                String::from_utf8_lossy(new_short)
            )));
        }
        // Same-name moves use the single source check. Otherwise a peer's
        // symbolic replacement is not the direct slot we agreed to overwrite.
        Some(Target::Direct(id, _)) if old == new => Expected::Id(*id),
        Some(Target::Direct(id, _)) => Expected::Direct(*id),
        _ => return Err(Error::unsupported("overwrite symbolic branch")),
    };
    let id = match source {
        Some(Target::Direct(id, _)) => Some(id),
        None => None,
        Some(Target::Symbolic(_)) => {
            let copying = opts.copy || ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable;
            let verb = if copying { "copying" } else { "renaming" };
            eprintln!("error: refname {} is a symbolic ref, {verb} it is not supported", String::from_utf8_lossy(&old));
            return Err(Error::invalid(if opts.copy { "branch copy failed" } else { "branch rename failed" }));
        }
    };
    let check_usage = || {
        let moving = opts.rename && (old != new || from == to);
        let used = Protected::read(ctx, store, moving.then_some(old.as_slice()))?;
        if moving && used.get(&old)?.is_some() {
            return Err(Error::invalid("cannot rename a branch in use by an operation"));
        }
        // An existing unborn checkout is allowed, but not one acquired while waiting.
        let occupant = used.get(&new)?;
        if from != to
            && destination.is_some()
            && chain.as_ref().is_none_or(|reset| !reset.dangling())
            && let Some((path, _)) = &occupant
        {
            return Err(Error::invalid(format!(
                "cannot force update the branch '{}' used by worktree at '{}'",
                String::from_utf8_lossy(new_short),
                path.display()
            )));
        }
        Ok(occupant)
    };
    let occupant = check_usage()?;
    let checkouts = || {
        let mut sources = Vec::new();
        let mut destinations = Vec::new();
        if opts.rename || chain.is_some() {
            for wt in stable_registrations(ctx)? {
                let target = wt
                    .observe_refs(|| store.read(RefName::new(&wt.head)?))?
                    .ok_or_else(|| Error::invalid("worktree changed during branch relocation"))?;
                let Some(Target::Symbolic(branch)) = target else { continue };
                if opts.rename && branch == old {
                    sources.push((wt.dir, wt.root));
                } else if chain.is_some() && branch == new {
                    // A resolved HEAD alone would identify the missing referent, not this link.
                    destinations.push((wt.dir, wt.root));
                }
            }
        }
        Ok::<_, Error>((sources, destinations))
    };
    let paths = checkouts()?;
    let mut heads = Vec::new();
    for (dir, root) in &paths.0 {
        heads.push((refs::worktree_store::<H>(ctx, dir)?, root));
    }
    if id.is_none() && heads.is_empty() {
        return Err(Error::invalid(format!("no branch named '{}'", String::from_utf8_lossy(from))));
    }
    let prefix = if opts.copy { b"Branch: copied ".as_slice() } else { b"Branch: renamed " };
    let message = [prefix, &old, b" to ", &new].concat();
    let old_section = [b"branch.".as_slice(), old_short].concat();
    let new_section = [b"branch.".as_slice(), new_short].concat();
    let mut late = None;
    let mut check_selection = || {
        let sections = [old_section.clone(), new_section.clone()].into();
        if !super::deletion::unchanged(ctx, &sections, false, false, false)? {
            return Err(Error::invalid("branch configuration changed during relocation"));
        }
        if opts.names.len() == 1 && store.resolve(RefName::new(b"HEAD")?)?.name != head.name {
            return Err(Error::invalid("checkout changed during branch relocation"));
        }
        super::check_selection(ctx, store, &mut settings, &head.name, &[(from, &old), (to, &new)])
    };
    // Reftable skips the branch record itself for a same-name move. HEAD still gets its own update.
    if let Some(id) = id
        && (old != new || ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files)
    {
        let source = Edit {
            name: src,
            expected: Expected::Id(id),
            change: if opts.copy { Change::Verify } else { Change::Delete },
            follow: Follow::NoDeref,
            message: &message,
        };
        let target = Edit { name: dest, expected, change: Change::Set(id), follow: Follow::NoDeref, message: &message };
        let check = || {
            check_selection()?;
            if check_usage()? != occupant || checkouts()? != paths {
                return Err(Error::invalid("checkout changed during branch relocation"));
            }
            if let Some(before) = &chain {
                // The destination lock protects only the first hop, not its referents.
                let changed = || Error::invalid("symbolic destination changed during branch relocation");
                let first = store.read(dest)?.ok_or_else(changed)?;
                if Reset::follow(store, dest, first, false)? != *before {
                    return Err(changed());
                }
            }
            Ok(())
        };
        if let Err(error) = refs::transfer(ctx, &[source, target], fori_refs::Relocation::Branch, check) {
            if error.is_ref_published() {
                // Do not leave HEAD pointing at the removed source when only maintenance failed.
                if !matches!(store.read(dest)?, Some(Target::Direct(current, _)) if current == id)
                    || opts.rename && store.read(src)?.is_some()
                {
                    return Err(error);
                }
                late = Some(error);
            } else if matches!(error.reason(), fori_core::Reason::Invalid(msg) if msg.contains("' exists; cannot create '"))
            {
                eprintln!("error: {error}");
                return Err(Error::invalid(if opts.copy { "branch copy failed" } else { "branch rename failed" }));
            } else {
                return Err(error);
            }
        }
    } else {
        check_selection()?;
    }
    if misnamed {
        let branch = String::from_utf8_lossy(old_short);
        if opts.copy {
            eprintln!("warning: created a copy of a misnamed branch '{branch}'");
        } else {
            eprintln!("warning: renamed a misnamed branch '{branch}' away");
        }
    }
    // Another writer can acquire either name after the branch locks are released.
    // Never attach a checkout or transfer settings to a replacement branch.
    let check_branches = || {
        let target = store.read(dest)?;
        let valid = match id {
            Some(id) => matches!(target, Some(Target::Direct(current, _)) if current == id),
            None => &target == destination,
        };
        if !valid {
            return Err(Error::invalid("branch destination changed during relocation"));
        }
        if old != new {
            let current = store.read(src)?;
            if opts.copy {
                if !matches!(current, Some(Target::Direct(tip, _)) if Some(tip) == id) {
                    return Err(Error::invalid("branch source changed during copy"));
                }
            } else if current.is_some() && !same_slot(ctx, &old, &new)? {
                return Err(Error::invalid("branch source recreated during rename"));
            }
        }
        Ok(())
    };
    // The branch is already published. A locked HEAD must not prevent
    // other worktrees from following it to its new name.
    let mut failed = false;
    for (store, root) in heads {
        check_branches().map_err(|error| {
            if id.is_some() && old != new {
                eprintln!("warning: branch rename was published; check HEAD and branch settings before continuing");
                error.after_ref_publication()
            } else {
                error
            }
        })?;
        let edit = Edit {
            name: RefName::new(b"HEAD")?,
            // refs_update_symref reports the null old ID to transaction hooks.
            expected: Expected::Any,
            change: Change::Symbolic(dest),
            follow: Follow::NoDeref,
            message: &message,
        };
        let before = Target::Symbolic(old.clone());
        if let Err(error) =
            refs::try_publish_observed(ctx, &*store, edit, &ctx.repo.config.reflog_ident()?, Some(&before))?
        {
            if error.is_ref_published() {
                if let Some(previous) = late.replace(error) {
                    eprintln!("error: {previous}");
                }
            } else {
                eprintln!("error: {error}");
                eprintln!("error: HEAD of working tree {} is not updated", root.display());
                failed = true;
            }
        }
    }
    if failed {
        if let Some(error) = late {
            eprintln!("error: {error}");
        }
        return Err(Error::invalid(format!(
            "branch renamed to {}, but HEAD is not updated",
            String::from_utf8_lossy(to)
        )));
    }
    if opts.copy && old == new {
        return late.map_or(Ok(ExitStatus::Success), Err);
    }
    let path = ctx.repo.layout.common_dir.join("config");
    let request = config::Request::Copy {
        path: &path,
        expected: &ctx.repo.config,
        old: &old_section,
        new: &new_section,
        remove_source: opts.rename,
        check: &check_branches,
    };
    config::edit_local(ctx, request).map_err(|error| {
        if let Some(previous) = &late {
            eprintln!("error: {previous}");
        }
        if old == new {
            return error;
        }
        eprintln!("warning: branch change was published; check branch settings before repeating it");
        error.after_ref_publication()
    })?;
    late.map_or(Ok(ExitStatus::Success), Err)
}

// A case-only rename on a folding volume can still resolve through the old
// spelling. Two hard-linked directory entries are not the same branch slot.
fn same_slot(ctx: &Context<'_>, old: &[u8], new: &[u8]) -> Result<bool> {
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
    let layout = &ctx.repo.layout;
    if layout.ref_storage != fori_repo::RefStorage::Files {
        return Ok(false);
    }
    let identity = |name: &[u8]| {
        let path = layout.ref_dirs().1.join(std::ffi::OsStr::from_bytes(name));
        match path.symlink_metadata() {
            Ok(m) if m.is_file() && m.nlink() == 1 => Ok(Some((m.dev(), m.ino()))),
            Ok(_) => Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::io("inspect branch alias", &path, e)),
        }
    };
    let Some(old) = identity(old)? else { return Ok(false) };
    Ok(identity(new)? == Some(old))
}
