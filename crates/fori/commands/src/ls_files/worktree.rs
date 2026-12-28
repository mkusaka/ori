use super::Output;
use crate::{Context, revision, stage::Snapshot, working};
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use fori_index::Comparison;
use fori_work::{Cleaner, Observation, Selection, Untracked, scan_pages};
use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Change {
    Clean,
    Missing,
    Modified,
}

fn gitlink<H: HashKind>(ctx: &Context<'_>, path: &[u8], id: Id<H>) -> Result<bool> {
    let cwd = ctx.root()?.join(OsStr::from_bytes(path));
    if !cwd.join(".git").try_exists().map_err(|e| Error::io("inspect submodule", &cwd, e))? {
        return Ok(false);
    }
    let repo = fori_repo::Repository::discover(&cwd, &ctx.overrides)?;
    if repo.layout.worktree.as_ref() != Some(&cwd) || repo.layout.format != ctx.repo.layout.format {
        return Err(Error::unsupported("submodule layout"));
    }
    Ok(revision::head::<H>(&repo.layout)?.id.is_some_and(|head| head != id))
}

pub(super) fn observe<H: HashKind>(
    ctx: &Context<'_>,
    base: &Snapshot<H>,
    output: &mut Output<'_, H>,
) -> Result<Vec<Change>> {
    let opts = output.opts;
    let mut dirty = Vec::new();
    if opts.others {
        if !opts.exclude {
            return Err(Error::unsupported("ls-files --others without --exclude-standard"));
        }
        scan_pages(&ctx.repo, &base.index, Selection::All(Untracked::All), |page| {
            for path in page.untracked() {
                output.other(path)?;
            }
            Ok(())
        })?;
    }
    if !opts.deleted && !opts.modified {
        return Ok(dirty);
    }
    dirty.resize(base.index.len(), Change::Clean);
    let policy = working::policy(ctx)?;
    let mut reader = output.store.reader();
    let mut cleaner = Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| {
        if reader.read(id, buf)? != ObjectKind::Blob {
            return Err(Error::corrupt("expected blob"));
        }
        Ok(())
    })?;
    let mut data = Vec::new();
    let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
    scan_pages(&ctx.repo, &base.index, Selection::All(Untracked::No), |page| {
        for (slot, observation) in page.tracked() {
            let entry = base.index.entry(slot)?;
            if entry.flags.skip_worktree || !output.selected(entry.path)? {
                continue;
            }
            let change = dirty.get_mut(slot.index()).ok_or_else(|| Error::corrupt("missing scan slot"))?;
            let Observation::Present(file) = observation else {
                *change = Change::Missing;
                continue;
            };
            if !opts.modified || entry.flags.assume_valid {
                continue;
            }
            let sub = entry.mode == 0o160000 && file.mode & 0o170000 == 0o040000 && gitlink(ctx, entry.path, entry.id)?;
            let comparison = entry.stat.compare(entry.mode, &file.stat, file.mode, policy, entry.id == empty, sub);
            let modified = match comparison {
                _ if entry.flags.intent_to_add => true,
                Comparison::Clean if !entry.stat.is_racy(entry.mode, base.timestamp(), policy.nanoseconds) => false,
                Comparison::ModeChanged | Comparison::TypeChanged => true,
                Comparison::DataChanged if entry.stat.size != 0 || entry.mode == 0o160000 => true,
                _ => {
                    data.clear();
                    cleaner.read(entry.path, &file, &mut data)?;
                    hash_object::<H>(ObjectKind::Blob, &data)? != entry.id
                }
            };
            if modified {
                *change = Change::Modified;
            }
        }
        Ok(())
    })?;
    Ok(dirty)
}
