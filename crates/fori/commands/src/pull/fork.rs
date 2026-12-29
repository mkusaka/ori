//! Identify the replay boundary before fetch changes the tracking ref.
use crate::{Context, effects::refs, ranges, revision, transfer::refspec::Spec};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_refs::RefName;
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

// Git builtin/pull.c:get_tracking_branch and get_upstream_branch.
fn tracking(ctx: &Context<'_>, branch: &[u8], args: &[OsString]) -> Result<Option<Vec<u8>>> {
    let mut options = true;
    let mut args = args.iter().map(|arg| arg.as_bytes());
    let mut positional = std::iter::from_fn(|| {
        while let Some(arg) = args.next() {
            if !options || !arg.starts_with(b"-") {
                return Some(arg);
            }
            match arg {
                b"--" => options = false,
                b"--depth" | b"--deepen" | b"--filter" => {
                    args.next();
                }
                _ => (),
            }
        }
        None
    });
    let Some(remote) = positional.next() else { return Ok(Some(b"@{upstream}".to_vec())) };
    let Some(spec) = positional.next() else {
        let key = [b"branch.".as_slice(), branch, b".remote"].concat();
        let configured = ctx.repo.config.entries().rev().find(|(_, k, _)| *k == key).and_then(|(_, _, v)| v);
        return Ok((configured.unwrap_or(b"origin") == remote).then(|| b"@{upstream}".to_vec()));
    };
    let src = Spec::fetch(spec)?.source;
    let short = if src.is_empty() {
        b"HEAD".as_slice()
    } else if let Some(short) = src.strip_prefix(b"refs/heads/").or_else(|| src.strip_prefix(b"heads/")) {
        short
    } else if src.starts_with(b"refs/") || src.starts_with(b"remotes/") || src.starts_with(b"tags/") {
        return Ok(None);
    } else {
        src
    };
    Ok(Some(if remote == b"." {
        [b"refs/heads/".as_slice(), short].concat()
    } else {
        [b"refs/remotes/".as_slice(), remote, b"/", short].concat()
    }))
}

pub(super) fn preflight<H: HashKind>(
    ctx: &Context<'_>,
    tip: Id<H>,
    branch: Option<&[u8]>,
    args: &[OsString],
) -> Result<Option<Id<H>>> {
    let objects = ctx.objects::<H>()?;
    let mut graph = ranges::history(ctx, &objects)?;
    let tracked = branch
        .map(|name| tracking(ctx, name, args))
        .transpose()?
        .flatten()
        .and_then(|name| revision::resolve::<H>(ctx, &name).ok());
    let mut fork = None;
    if let Some(reference) = &tracked
        && let Some(name) = reference.name.as_deref()
    {
        let refs = refs::store::<H>(ctx)?;
        let name = RefName::new(name)?;
        let mut candidates = Vec::new();
        if refs.reflog_exists(name)? {
            let log = refs.reflog(name)?;
            for (i, entry) in log.entries().enumerate() {
                for id in (i == 0).then_some(entry.old).into_iter().chain([entry.new]) {
                    if !id.is_null() && matches!(objects.header(&id), Ok((ObjectKind::Commit, _))) {
                        candidates.push(id);
                    }
                }
            }
        }
        fork = graph.fork_point(tip, reference.id, &candidates)?;
    }
    // A shared merge isn't a local replay operation. Check only the
    // segment that would be replayed, before any transfer can publish.
    let bases = match (fork, tracked) {
        (Some(id), _) => vec![id],
        (_, Some(reference)) => graph.merge_bases(tip, &[reference.id])?,
        _ => Vec::new(),
    };
    let mut pos = graph.position(tip)?;
    while !bases.contains(&graph.id(pos)?) {
        match graph.get(pos)?.parents {
            [] => break,
            [parent] => pos = *parent,
            _ => return Err(Error::unsupported("nonlinear rebase history")),
        }
    }
    Ok(fork)
}
