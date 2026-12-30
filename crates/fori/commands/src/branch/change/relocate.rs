use super::{Options, branch_name, config, in_use, protected::Protected, refs};
use crate::{Context, ExitStatus, worktree::registrations};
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
    let misnamed = opts.rename && (from == b"HEAD" || from.starts_with(b"-"));
    let old = if misnamed { [b"refs/heads/".as_slice(), from].concat() } else { branch_name(ctx, from)? };
    let new = branch_name(ctx, to)?;
    let src = RefName::new(&old)?;
    let dest = RefName::new(&new)?;
    let id = match store.read(src)? {
        Some(Target::Direct(id, _)) => Some(id),
        None if opts.rename => None,
        None if head.name == old || in_use(ctx, store, &old)?.is_some() => {
            return Err(Error::invalid(format!("no commit on branch '{}' yet", String::from_utf8_lossy(from))));
        }
        None => return Err(Error::invalid(format!("no branch named '{}'", String::from_utf8_lossy(from)))),
        Some(Target::Symbolic(_)) => {
            let copying = opts.copy || ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable;
            let verb = if copying { "copying" } else { "renaming" };
            eprintln!("error: refname {} is a symbolic ref, {verb} it is not supported", String::from_utf8_lossy(&old));
            return Err(Error::invalid(if opts.copy { "branch copy failed" } else { "branch rename failed" }));
        }
    };
    let destination = store.read(dest)?;
    let expected = match destination {
        Some(Target::Direct(id, _)) if old == new => Expected::Id(id),
        None => Expected::Missing,
        // A dangling symref does not occupy a branch name. Replace the link
        // itself, conditional on its exact target, never its missing referent.
        Some(Target::Symbolic(ref target)) if store.resolve(dest)?.id.is_none() => {
            Expected::Symbolic(RefName::new(target)?)
        }
        Some(_) if !opts.force => {
            return Err(Error::invalid(format!("a branch named '{}' already exists", String::from_utf8_lossy(to))));
        }
        Some(Target::Direct(id, _)) => Expected::Id(id),
        _ => return Err(Error::unsupported("overwrite symbolic branch")),
    };
    let check_usage = || {
        let used = Protected::read(ctx, store, opts.rename.then_some(old.as_slice()))?;
        if opts.rename && used.get(&old)?.is_some() {
            return Err(Error::invalid("cannot rename a branch in use by an operation"));
        }
        // An unborn HEAD can point at a missing destination after a partial worktree rename.
        if old != new
            && matches!(expected, Expected::Id(_))
            && let Some((path, _)) = used.get(&new)?
        {
            return Err(Error::invalid(format!(
                "cannot force update the branch '{}' used by worktree at '{}'",
                String::from_utf8_lossy(to),
                path.display()
            )));
        }
        Ok(())
    };
    check_usage()?;
    let mut heads = Vec::new();
    if opts.rename {
        for wt in registrations(ctx)? {
            if matches!(store.read(RefName::new(&wt.head)?)?,Some(Target::Symbolic(s)) if s==old) {
                heads.push((refs::worktree_store::<H>(ctx, &wt.dir)?, wt.root.clone()));
            }
        }
    }
    if id.is_none() && heads.is_empty() {
        return Err(Error::invalid(format!("no branch named '{}'", String::from_utf8_lossy(from))));
    }
    let prefix = if opts.copy { b"Branch: copied ".as_slice() } else { b"Branch: renamed " };
    let message = [prefix, &old, b" to ", &new].concat();
    let mut late = None;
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
            check_usage()?;
            if opts.rename {
                for wt in registrations(ctx)? {
                    if !heads.iter().any(|(_, root)| *root == wt.root)
                        && matches!(store.read(RefName::new(&wt.head)?)?, Some(Target::Symbolic(s)) if s == old)
                    {
                        return Err(Error::invalid("branch checked out during rename"));
                    }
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
    }
    if misnamed {
        eprintln!("warning: renamed a misnamed branch '{}' away", String::from_utf8_lossy(from));
    }
    // The branch is already published. A locked HEAD must not prevent
    // other worktrees from following it to its new name.
    let mut failed = false;
    for (store, root) in heads {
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
    let old = [b"branch.".as_slice(), from].concat();
    let new = [b"branch.".as_slice(), to].concat();
    let request = if opts.copy {
        config::Request::Copy { old: &old, new: &new }
    } else {
        config::Request::Section { old: &old, new: Some(&new) }
    };
    config::edit_local(ctx, request).inspect_err(|_| {
        if let Some(error) = &late {
            eprintln!("error: {error}");
        }
    })?;
    late.map_or(Ok(ExitStatus::Success), Err)
}
