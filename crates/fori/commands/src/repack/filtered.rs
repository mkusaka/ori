//! Local pack partitioning and read-only promisor enumeration.
use super::{Context, ExitStatus, Old, Stamp, prune, prune_packed};
use crate::fsck;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_odb::ObjectStore;
use std::collections::HashSet;

pub(super) fn limit(raw: &[u8]) -> Result<u64> {
    if raw == b"blob:none" {
        return Ok(0);
    }
    let value = raw.strip_prefix(b"blob:limit=").ok_or_else(|| Error::unsupported("repack filter"))?;
    u64::try_from(fori_repo::config_integer(value)?).map_err(|_| Error::invalid("invalid blob limit"))
}

pub(super) fn preview<H: HashKind>(ctx: &mut Context<'_>, limit: u64) -> Result<ExitStatus> {
    let layout = &ctx.repo.layout;
    if layout.worktree.is_some() {
        for name in ["MERGE_HEAD", "REVERT_HEAD", "CHERRY_PICK_HEAD", "BISECT_LOG", "rebase-merge", "rebase-apply"] {
            let path = layout.git_dir.join(name);
            if path.try_exists().map_err(|e| Error::io("stat", &path, e))? {
                return Err(Error::invalid("--drop-filtered cannot be used while another operation is in progress"));
            }
        }
    }
    let store = ctx.objects::<H>()?;
    let mut reader = store.reader();
    let mut candidates = HashSet::new();
    for dir in store.dirs() {
        for pack in prune_packed::midx_catalogs::<H>(&dir.join("pack"))? {
            if Stamp::get(&pack.path.with_extension("promisor"))?.is_none() {
                continue;
            }
            for row in 0..pack.catalog.count() {
                let id = pack.catalog.id(row)?;
                if matches!(reader.stored_header(&id)?, (ObjectKind::Blob, n) if n >= limit) {
                    candidates.insert(id);
                }
            }
        }
    }
    if layout.worktree.is_some() && !candidates.is_empty() {
        let mut indexed = false;
        fsck::index_roots(&store, &layout.git_dir, &layout.index_file, |id, _, source| {
            indexed |= matches!(source, fsck::IndexSource::Entry(_)) && candidates.contains(&id);
        })?;
        if indexed {
            return Err(Error::invalid("cannot drop a blob referenced by the current index"));
        }
    }
    let mut ids = candidates.into_iter().collect::<Vec<_>>();
    ids.sort_unstable();
    for id in ids {
        ctx.line(id.hex().as_bytes())?;
    }
    Ok(ExitStatus::Success)
}

pub(super) fn partition<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    limit: u64,
    ids: &mut Vec<Id<H>>,
    old: &[Old<H>],
) -> Result<Vec<Id<H>>> {
    // Explicit roots, including index entries, bypass tree-edge filters.
    let roots = prune::roots(ctx, store)?.into_iter().collect::<HashSet<_>>();
    let mut reader = store.reader();
    let mut ordinary = HashSet::new();
    for &id in ids.iter() {
        if roots.contains(&id) || !matches!(reader.stored_header(&id)?, (ObjectKind::Blob, n) if n >= limit) {
            ordinary.insert(id);
        }
    }
    ids.retain(|id| ordinary.contains(id));
    // Git's second output is the old packs minus the first output. Filtered
    // loose-only objects stay loose, and packed unreachable objects survive.
    let mut rest = Vec::new();
    for source in old {
        for row in 0..source.pack.catalog.count() {
            let id = source.pack.catalog.id(row)?;
            if ordinary.insert(id) {
                rest.push(id);
            }
        }
    }
    Ok(rest)
}
