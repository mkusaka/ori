//! Local pack partitioning and read-only promisor enumeration.
use super::{Context, ExitStatus, Old, Stamp, prune, prune_packed};
use crate::fsck;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_odb::ObjectStore;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

// No ordinary pack to rewrite and no reachable loose additions. Do not
// retire marked packs or prune any duplicates on this path.
pub(super) fn marked<H: HashKind>(ctx: &Context<'_>) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let root = &ctx.repo.layout.objects_dir;
    let unsupported = || Error::unsupported("incomplete or mixed promisor repack");
    let mut packs = super::prune_packed::repack_catalogs::<H>(&root.join("pack"))?;
    if packs.is_empty()
        || store.dirs().nth(1).is_some()
        || Stamp::get(&ctx.repo.layout.common_dir.join("shallow"))?.is_some()
    {
        return Err(unsupported());
    }
    let mut ids = HashSet::new();
    prune::mark_for_pack(&store, ctx, false, &mut ids, true, &[], None).map_err(|_| unsupported())?;
    for pack in &mut packs {
        if Stamp::get(&pack.path.with_extension("promisor"))?.is_none() || fori_odb::temporary_pack(&pack.path) {
            return Err(unsupported());
        }
        pack.verify()?;
        for i in 0..pack.catalog.count() {
            ids.remove(&pack.catalog.id(i)?);
        }
    }
    if !ids.is_empty() {
        return Err(unsupported());
    }
    Ok(ExitStatus::Success)
}

pub(super) fn destination(ctx: &Context<'_>, raw: &[u8]) -> Result<PathBuf> {
    let path = ctx.cwd.join(OsStr::from_bytes(raw));
    let invalid = || Error::invalid("invalid filtered pack destination");
    if raw.is_empty() || raw.ends_with(b"/") {
        return Err(invalid());
    }
    let dir = path.parent().ok_or_else(invalid)?.canonicalize().map_err(|_| invalid())?;
    if !dir.is_dir() || dir.starts_with(&ctx.repo.layout.objects_dir) {
        return Err(invalid());
    }
    Ok(dir.join(path.file_name().ok_or_else(invalid)?))
}

pub(super) fn output<H: HashKind>(prefix: &Path, sum: Id<H>) -> PathBuf {
    let mut name = prefix.as_os_str().to_owned();
    name.push(format!("-{sum}.pack"));
    name.into()
}

pub(super) fn check_output<H: HashKind>(
    prefix: &Path,
    sum: Id<H>,
    ids: &[Id<H>],
    copies: &mut Vec<(PathBuf, Stamp)>,
) -> Result<()> {
    let path = output(prefix, sum);
    let changed = || Error::invalid("filtered pack changed");
    for file in [path.clone(), path.with_extension("idx")] {
        let stamp = Stamp::get(&file)?.ok_or_else(changed)?;
        copies.push((file, stamp));
    }
    let index = crate::verify_pack::index::<H>(&path)?;
    index.verify_checksum()?;
    index.verify_contents()?;
    if index.checksum() != sum || index.count() != ids.len() {
        return Err(changed());
    }
    for id in ids {
        if index.find(id)?.is_none() {
            return Err(changed());
        }
    }
    Ok(())
}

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
            Ok(())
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

pub(super) fn spec(filters: &[&[u8]]) -> Result<Vec<u8>> {
    for raw in filters {
        if let Some(depth) = raw.strip_prefix(b"tree:") {
            super::revision::number(depth)?;
        } else {
            limit(raw)?;
        }
    }
    if let [one] = filters {
        return Ok(one.to_vec());
    }
    let mut raw = b"combine:".to_vec();
    raw.extend(filters.join(&b'+'));
    Ok(raw)
}

pub(super) fn partition<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    spec: &[u8],
    ids: &mut Vec<Id<H>>,
    old: &[Old<H>],
    kept: &HashSet<Id<H>>,
    pack_kept: bool,
) -> Result<Vec<Id<H>>> {
    let roots = prune::roots(ctx, store)?;
    let mut history = super::ranges::history(ctx, store)?;
    let selected = crate::pack_objects::filtered_closure(ctx, store, &mut history, &roots, &mut HashSet::new(), spec)?;
    let selected = selected.into_iter().collect::<HashSet<_>>();
    ids.retain(|id| selected.contains(id));
    let mut ordinary: HashSet<_> = ids.iter().copied().collect();
    // Git's second output is the old packs minus the first output. Filtered
    // loose-only objects stay loose, and packed unreachable objects survive.
    let mut rest = Vec::new();
    for source in old {
        for row in 0..source.pack.catalog.count() {
            let id = source.pack.catalog.id(row)?;
            // A negative kept input to --stdin-packs also excludes rows
            // shared with an ordinary donor. Retirement still backs them loose.
            if (pack_kept || !kept.contains(&id)) && ordinary.insert(id) {
                rest.push(id);
            }
        }
    }
    if pack_kept {
        rest.extend(kept.difference(&ordinary).copied());
        rest.sort_unstable();
    }
    Ok(rest)
}
