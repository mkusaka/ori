use super::{Options, branch_name, config, in_use, refs};
use crate::{
    Context, ExitStatus,
    worktree::{read, registrations},
};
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
    let old = branch_name(ctx, from)?;
    let new = branch_name(ctx, to)?;
    let src = RefName::new(&old)?;
    let dest = RefName::new(&new)?;
    let id = match store.read(src)? {
        Some(Target::Direct(id, _)) => Some(id),
        None if opts.rename => None,
        None => return Err(Error::invalid(format!("no branch named '{}'", String::from_utf8_lossy(from)))),
        Some(Target::Symbolic(_)) => {
            let copying = opts.copy || ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable;
            let verb = if copying { "copying" } else { "renaming" };
            eprintln!("error: refname {} is a symbolic ref, {verb} it is not supported", String::from_utf8_lossy(&old));
            return Err(Error::invalid(if opts.copy { "branch copy failed" } else { "branch rename failed" }));
        }
    };
    let expected = match store.read(dest)? {
        Some(Target::Direct(id, _)) if old == new => Expected::Id(id),
        None => Expected::Missing,
        Some(_) if !opts.force => {
            return Err(Error::invalid(format!("a branch named '{}' already exists", String::from_utf8_lossy(to))));
        }
        Some(Target::Direct(id, _)) => Expected::Id(id),
        _ => return Err(Error::unsupported("overwrite symbolic branch")),
    };
    if old != new
        && let Some((path, _)) = in_use(ctx, store, &new)?
    {
        return Err(Error::invalid(format!(
            "cannot force update the branch '{}' used by worktree at '{}'",
            String::from_utf8_lossy(to),
            path.display()
        )));
    }
    let mut heads = Vec::new();
    if opts.rename {
        for wt in registrations(ctx)? {
            for file in ["rebase-merge/head-name", "rebase-apply/head-name", "rebase-merge/update-refs", "BISECT_START"]
            {
                if file == "BISECT_START" && read(&wt.dir.join("BISECT_LOG"))?.is_none() {
                    continue;
                }
                if read(&wt.dir.join(file))?
                    .is_some_and(|s| s.split(|&b| b == b'\n').any(|line| line == old || line == from))
                {
                    return Err(Error::invalid("cannot rename a branch in use by an operation"));
                }
            }
            if matches!(store.read(RefName::new(&wt.head)?)?,Some(Target::Symbolic(s)) if s==old) {
                heads.push(refs::worktree_store::<H>(ctx, &wt.dir)?);
            }
        }
    }
    if id.is_none() && heads.is_empty() {
        return Err(Error::invalid(format!("no branch named '{}'", String::from_utf8_lossy(from))));
    }
    let prefix = if opts.copy { b"Branch: copied ".as_slice() } else { b"Branch: renamed " };
    let message = [prefix, &old, b" to ", &new].concat();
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
        refs::relocate(ctx, &[source, target])?;
    }
    for store in heads {
        let edit = Edit {
            name: RefName::new(b"HEAD")?,
            // refs_update_symref reports the null old ID to transaction hooks.
            expected: Expected::Any,
            change: Change::Symbolic(dest),
            follow: Follow::NoDeref,
            message: &message,
        };
        refs::publish(ctx, &*store, &[edit], false)?;
    }
    let old = [b"branch.".as_slice(), from].concat();
    let new = [b"branch.".as_slice(), to].concat();
    let request = if opts.copy {
        config::Request::Copy { old: &old, new: &new }
    } else {
        config::Request::Section { old: &old, new: Some(&new) }
    };
    config::edit_local(ctx, request)?;
    Ok(ExitStatus::Success)
}
