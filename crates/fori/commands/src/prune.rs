//! Stored reachability, independent of revision display, grafts or replace refs.
use crate::prune_packed::Stamp;
use crate::{Context, ExitStatus, count_objects, fsck, prune_packed, revision};
use fori_core::{Error, FileMode, Format, HashKind, Id, Lock, ObjectKind, Result, Sha1, Sha256};
use fori_odb::{ObjectStore, ReadPack};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) mod race;
pub(super) mod root_set;
mod walk;
use root_set::{Roots, Source};

// These are not all visible in a refs/ iteration, even with reftable.
// ORIG_HEAD records a previous tip, not a live operation. A rebase has
// its own orig-head below; ordinary resets rely on reflog retention.
const SPECIAL: &[&str] = &[
    "FETCH_HEAD",
    "MERGE_HEAD",
    "AUTO_MERGE",
    "MERGE_AUTOSTASH",
    "NOTES_MERGE_PARTIAL",
    "NOTES_MERGE_REF",
    "REBASE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_HEAD",
    "BISECT_EXPECTED_REV",
    "BISECT_START",
    "REBASE_AUTOSTASH",
    "sequencer/head",
    "sequencer/abort-safety",
    "sequencer/autostash",
    "rebase-apply/orig-head",
    "rebase-apply/onto",
    "rebase-apply/original-commit",
    "rebase-apply/autostash",
    "rebase-merge/orig-head",
    "rebase-merge/onto",
    "rebase-merge/stopped-sha",
    "rebase-merge/autostash",
    "rebase-merge/rewritten-list",
    "rebase-merge/rewritten-pending",
    "rebase-merge/update-refs",
];

fn operation_ids<H: HashKind>(dir: &Path, roots: &mut Roots<Id<H>>) -> Result<()> {
    for name in SPECIAL {
        let path = dir.join(name);
        let file = match fs::File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io("read operation state", path, e)),
        };
        if !file.metadata().map_err(|e| Error::io("stat", &path, e))?.is_file() {
            return Err(Error::invalid("invalid operation file"));
        }
        let mut input = io::BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            if input.by_ref().take(1 << 20).read_until(b'\n', &mut line).map_err(|e| Error::io("read", &path, e))? == 0
            {
                break;
            }
            if line.len() == 1 << 20 {
                return Err(Error::invalid("oversized operation record"));
            }
            for value in line.split(u8::is_ascii_whitespace) {
                if value.len() == H::LEN * 2
                    && let Some(id) = Id::<H>::from_hex(value)
                    && !id.is_null()
                {
                    roots.record(Source::Operation, id);
                }
            }
        }
    }
    Ok(())
}

pub(super) fn roots<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>) -> Result<Vec<Id<H>>> {
    Ok(plan_roots(ctx, store, false, &[], None)?.into_all())
}

/// A successful stored-link walk can be reused only with the same roots.
/// The caller must also prove that its entire ordinary closure was published.
pub(super) struct CheckedRoots<H: HashKind>(Vec<Id<H>>, Vec<Id<H>>, Option<Stamp>);
impl<H: HashKind> CheckedRoots<H> {
    fn from_roots(roots: &Roots<Id<H>>, shallow: Option<Stamp>) -> Self {
        let normalize = |mut ids: Vec<_>| {
            ids.sort_unstable();
            ids.dedup();
            ids
        };
        Self(normalize(roots.ordinary.clone()), normalize(roots.operations.clone()), shallow)
    }

    pub(super) fn shallow(&self) -> Option<Stamp> {
        self.2
    }

    pub(super) fn current(&self, ctx: &Context<'_>, store: &ObjectStore<H>) -> Result<bool> {
        let shallow = ctx.repo.layout.common_dir.join("shallow");
        if store.dirs().nth(1).is_some() || Stamp::get(&shallow)? != self.2 {
            return Ok(false);
        }
        let current = Self::from_roots(&plan_roots(ctx, store, false, &[], None)?, self.2);
        Ok(current.0 == self.0 && current.1 == self.1)
    }
}

pub(super) struct RepackCheck<'a, H: HashKind> {
    pub(super) roots: Option<&'a mut Option<CheckedRoots<H>>>,
    pub(super) pack: Option<&'a mut Option<ReadPack<H>>>,
    pub(super) names: Option<&'a mut HashMap<Id<H>, u32>>,
}

/// Placement is not permission to expire. Git leaves operation-only objects
/// loose or records them with their actual ages in cruft. Check the entire
/// closure here, but don't promote it into a fresh ordinary pack. Retirement
/// still requires a replacement and prune always includes operation roots.
pub(super) fn mark_for_pack<H: HashKind>(
    store: &ObjectStore<H>,
    ctx: &Context<'_>,
    expire_logs: bool,
    seen: &mut HashSet<Id<H>>,
    deleting: bool,
    recent: &[Id<H>],
    mut proof: Option<RepackCheck<'_, H>>,
) -> Result<Vec<Id<H>>> {
    let roots = {
        let _phase = fori_core::trace::region("fori-repack", "roots");
        plan_roots(ctx, store, expire_logs, recent, None)?
    };
    let _phase = fori_core::trace::region("fori-repack", "walk");
    let complete = deleting && seen.is_empty();
    let checked =
        (complete && proof.as_ref().is_some_and(|p| p.roots.is_some())).then(|| CheckedRoots::from_roots(&roots, None));
    if !complete && let Some(proof) = &mut proof {
        proof.pack = None;
    }
    let mode = if deleting { Bodies::Verified } else { Bodies::RetainedPack };
    let walk = if deleting { Bodies::VerifiedPack } else { mode };
    let ids = expand_with_receipt(store, roots.ordinary, seen, walk, None, None, proof.as_mut())?;
    for id in expand(store, roots.operations, seen, mode, None, None)? {
        seen.remove(&id);
    }
    if let Some(slot) = proof.and_then(|p| p.roots) {
        *slot = checked;
    }
    Ok(ids)
}

/// What an incremental repack has to place. As in Git's pack-objects
/// --unpacked, the tree of a packed commit is not walked. It selects objects to
/// add to a new pack and authorizes no deletion.
pub(super) fn mark_unpacked<H: HashKind>(
    store: &ObjectStore<H>,
    ctx: &Context<'_>,
    expire_logs: bool,
    seen: &mut HashSet<Id<H>>,
) -> Result<Vec<Id<H>>> {
    let packed = store.pack_membership()?;
    let mut incremental = Incremental { packed: &packed, graph: None, index_trees: HashSet::new() };
    let roots = {
        let _phase = fori_core::trace::region("fori-repack", "incremental-roots");
        plan_roots(ctx, store, expire_logs, &[], Some(&mut incremental))?.ordinary
    };
    let _phase = fori_core::trace::region("fori-repack", "incremental-walk");
    if ctx.repo.config.boolean("core.commitgraph", true)? {
        incremental.graph = fori_history::Graph::open_for_repack(&ctx.repo.layout.objects_dir);
    }
    expand(store, roots, seen, Bodies::RetainedPack, None, Some(&incremental))
}

pub(super) fn mark_shallow<H: HashKind>(
    store: &ObjectStore<H>,
    ctx: &Context<'_>,
    seen: &mut HashSet<Id<H>>,
    stamp: Stamp,
    recent: &[Id<H>],
    proof: &mut Option<CheckedRoots<H>>,
) -> Result<Vec<Id<H>>> {
    let _phase = fori_core::trace::region("fori-repack", "shallow-walk");
    let boundaries = repack_boundaries(ctx, stamp)?;
    let roots = plan_roots(ctx, store, false, recent, None)?;
    let checked = seen.is_empty().then(|| CheckedRoots::from_roots(&roots, Some(stamp)));
    let ids = expand(store, roots.ordinary, seen, Bodies::VerifiedPack, Some(&boundaries), None)?;
    for id in expand(store, roots.operations, seen, Bodies::Verified, Some(&boundaries), None)? {
        seen.remove(&id);
    }
    *proof = checked;
    Ok(ids)
}

fn repack_boundaries<H: HashKind>(ctx: &Context<'_>, stamp: Stamp) -> Result<Boundaries<H>> {
    let path = ctx.repo.layout.common_dir.join("shallow");
    let mut boundaries = Boundaries::default();
    boundaries.shallow.extend(crate::transfer::shallow::read::<H>(&path)?);
    if !stamp.matches(&path) {
        return Err(Error::invalid("shallow boundary changed"));
    }
    Ok(boundaries)
}

// Check dependencies of kept packs without changing what goes in the new pack.
pub(super) fn check_kept<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    kept: &HashSet<Id<H>>,
    seen: &mut HashSet<Id<H>>,
    shallow: Option<Stamp>,
) -> Result<()> {
    let mut roots = Roots::empty();
    #[allow(clippy::iter_over_hash_type)] // Sort the resulting roots before reporting any failure.
    for &id in kept {
        roots.record(Source::Kept, id);
    }
    roots.ordinary.sort_unstable();
    let boundaries = shallow.map(|stamp| repack_boundaries(ctx, stamp)).transpose()?;
    for id in expand(store, roots.into_all(), seen, Bodies::Verified, boundaries.as_ref(), None)? {
        seen.remove(&id);
    }
    Ok(())
}

fn plan_roots<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    expire_logs: bool,
    recent: &[Id<H>],
    mut incremental: Option<&mut Incremental<'_, H>>,
) -> Result<Roots<Id<H>>> {
    let mut roots = Roots::empty();
    for &id in recent {
        roots.record(Source::Recent, id);
    }
    // Roots of a repeated scan only add to those found before.
    let scan = fsck::retry_root_scan(&ctx.repo.layout, || {
        read_roots(ctx, store, expire_logs, &mut roots, incremental.as_deref_mut())
    });
    roots.finish(scan)
}

fn read_roots<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    expire_logs: bool,
    roots: &mut Roots<Id<H>>,
    mut incremental: Option<&mut Incremental<'_, H>>,
) -> Result<()> {
    let expiry = expire_logs.then(|| crate::reflog::expire::Policy::new(ctx, [None, None])).transpose()?;
    let mut history = None;
    let layout = &ctx.repo.layout;
    let dirs = fsck::worktrees(layout)?;
    let changed = || Error::invalid("worktree changed during retention scan");
    let generations =
        dirs[1..].iter().map(|dir| Ok((dir.as_path(), fsck::worktree_id(dir)?))).collect::<Result<HashMap<_, _>>>()?;
    #[cfg(test)]
    fsck::race_point();
    let mut vanished = HashSet::new();
    fsck::retention_roots(ctx, &dirs, !expire_logs, Some(&mut vanished), |id, source| roots.record(source, id))?;
    let mut reader = store.reader();
    let mut scan = |dir: &Path| -> Result<()> {
        operation_ids(dir, roots)?;
        // Root refs may have no loose file (e.g. AUTO_MERGE in reftable).
        let refs = fsck::worktree_refs::<H>(layout, dir);
        // GC expires logs before repacking. Project the same cuts for planning
        // without changing a log yet. Actual prune always rereads every root.
        if let Some(policy) = &expiry {
            for name in refs.reflog_names()? {
                let key = fori_refs::RefName::new(&name)?;
                if dir != layout.git_dir && key.split_scope().0 == fori_refs::Scope::Shared {
                    continue;
                }
                let log = refs.reflog_for_edit(key)?;
                let cut = policy.cut_for_image(ctx, refs.as_ref(), key, &log, &mut history)?;
                for (pos, entry) in log.checked_entries().rev().enumerate() {
                    let entry = entry?;
                    if !cut.removes(pos, &entry) {
                        for (id, source) in [(entry.old, Source::LogOld), (entry.new, Source::LogNew)] {
                            if !id.is_null() {
                                roots.record(source, id);
                            }
                        }
                    }
                }
            }
        }
        for name in SPECIAL.iter().take_while(|name| !name.contains('/')) {
            let key = fori_refs::RefName::new(name.as_bytes())?;
            if key.is_root()
                && let Some(id) = refs.resolve(key)?.id
            {
                roots.record(Source::Operation, id);
            }
        }
        let index = dir.join("index");
        let mut visit = |id: Id<H>, kind: ObjectKind, source: fsck::IndexSource<'_>| {
            if let Some(selection) = &mut incremental {
                if kind == ObjectKind::Blob && (selection.packed)(&id)? {
                    return Ok(());
                }
                if kind == ObjectKind::Tree {
                    // Check the type when opening the tree, not also at discovery.
                    selection.index_trees.insert(id);
                    roots.record(Source::CacheTree, id);
                    return Ok(());
                }
            }
            walk::checked_kind(kind as u8, reader.link_kind(&id).map(|actual| actual as u8), || {
                Error::corrupt("object type disagrees with index")
            })?;
            let source = if matches!(source, fsck::IndexSource::CacheTree) { Source::CacheTree } else { Source::Index };
            roots.record(source, id);
            Ok(())
        };
        fsck::index_roots(store, dir, &index, &mut visit)?;
        if dir == layout.git_dir && layout.index_file != index {
            fsck::index_roots(store, dir, &layout.index_file, visit)?;
        }
        Ok(())
    };
    for (i, dir) in dirs.iter().enumerate() {
        let peer = i != 0 && dir != &layout.git_dir;
        let before = if peer { fsck::worktree_id(dir)? } else { None };
        if peer && before.is_none() {
            vanished.insert(dir.clone());
            continue;
        }
        let result = scan(dir);
        if peer {
            let after = fsck::worktree_id(dir)?;
            if after.is_none()
                && result.as_ref().is_err_and(|e| {
                    e.is_not_found()
                        && matches!(e.reason(), fori_core::Reason::Io { path, .. } if path.starts_with(dir))
                })
            {
                vanished.insert(dir.clone());
                continue;
            }
            if after.is_some() && after != before {
                return Err(changed());
            }
        }
        result?;
    }
    // A new unscanned registration is not interchangeable with one that went away.
    // Re-list even after a disappearance; only a retired registration may be dropped.
    // A skipped one that is back is unread, even under the same inode.
    #[cfg(test)]
    fsck::race_point();
    for dir in &fsck::worktrees(layout)?[1..] {
        let id = fsck::worktree_id(dir)?.ok_or_else(changed)?;
        if vanished.contains(dir) || generations.get(dir.as_path()).copied().flatten() != Some(id) {
            return Err(changed());
        }
    }
    Ok(())
}

/// Add recent roots to a verified retention walk before retiring packs.
pub(super) fn mark_recent<H: HashKind>(
    store: &ObjectStore<H>,
    recent: impl IntoIterator<Item = Id<H>>,
    seen: &mut HashSet<Id<H>>,
) -> Result<()> {
    let mut roots = Roots::empty();
    for id in recent {
        roots.record(Source::Recent, id);
    }
    expand(store, roots.into_all(), seen, Bodies::Verified, None, None)?;
    Ok(())
}

pub(super) fn mark<H: HashKind>(
    store: &ObjectStore<H>,
    pending: Vec<Id<H>>,
    seen: &mut HashSet<Id<H>>,
) -> Result<Vec<Id<H>>> {
    expand(store, pending, seen, Bodies::Headers, None, None)
}

#[derive(Default)]
struct Boundaries<H: HashKind> {
    shallow: BTreeSet<Id<H>>,
    promisor: HashSet<Id<H>>,
}

/// Only placement may omit packed leaves and use graph parents.
struct Incremental<'a, H: HashKind> {
    packed: &'a dyn Fn(&Id<H>) -> Result<bool>,
    graph: Option<fori_history::Graph<H>>,
    index_trees: HashSet<Id<H>>,
}

struct Walk<'a, H: HashKind, F> {
    seen: &'a mut HashSet<Id<H>>,
    order: Vec<Id<H>>,
    queued: Option<HashSet<Id<H>>>,
    links: F,
}

impl<H: HashKind, F: FnMut(Id<H>, &HashSet<Id<H>>, &mut Option<HashSet<Id<H>>>, &mut Vec<Id<H>>) -> Result<()>>
    walk::Walk<Id<H>, Error> for Walk<'_, H, F>
{
    fn discover(&mut self, id: Id<H>) -> bool {
        if let Some(queued) = &mut self.queued {
            queued.remove(&id);
        }
        if !self.seen.insert(id) {
            return false;
        }
        self.order.push(id);
        true
    }

    fn links(&mut self, id: Id<H>, pending: &mut Vec<Id<H>>) -> Result<()> {
        (self.links)(id, self.seen, &mut self.queued, pending)
    }
}

#[derive(Clone, Copy)]
enum Bodies {
    Headers,
    RetainedPack,
    Verified,
    VerifiedPack,
}

fn expand<H: HashKind>(
    store: &ObjectStore<H>,
    pending: Vec<Id<H>>,
    seen: &mut HashSet<Id<H>>,
    bodies: Bodies,
    boundaries: Option<&Boundaries<H>>,
    incremental: Option<&Incremental<'_, H>>,
) -> Result<Vec<Id<H>>> {
    expand_with_receipt(store, pending, seen, bodies, boundaries, incremental, None)
}

fn expand_with_receipt<H: HashKind>(
    store: &ObjectStore<H>,
    pending: Vec<Id<H>>,
    seen: &mut HashSet<Id<H>>,
    bodies: Bodies,
    boundaries: Option<&Boundaries<H>>,
    incremental: Option<&Incremental<'_, H>>,
    proof: Option<&mut RepackCheck<'_, H>>,
) -> Result<Vec<Id<H>>> {
    let (receipt, mut names) = proof.map_or((None, None), |p| (p.pack.as_deref_mut(), p.names.as_deref_mut()));
    let mut reader = store.reader();
    let retained = matches!(bodies, Bodies::RetainedPack);
    if (retained || matches!(bodies, Bodies::VerifiedPack)) && !pending.is_empty() {
        let track = receipt.is_some() && seen.is_empty() && boundaries.is_none() && incremental.is_none();
        reader.prepare_links(track, retained)?;
    }
    // Prune queues the whole pack in physical order. Keep those reads
    // sequential instead of pulling a later, already queued child forward.
    let mut queued =
        (matches!(bodies, Bodies::VerifiedPack) && pending.len() >= 8192).then(|| pending.iter().copied().collect());
    let whole_pack = queued.as_ref().is_some_and(|roots| reader.covers_link_pack(roots));
    if whole_pack {
        queued = None;
    }
    let mut bytes = Vec::new();
    let mut runs = fori_diff::TreeRuns::default();
    let strict = matches!(bodies, Bodies::Verified | Bodies::VerifiedPack);
    // Before a visit this is a claim; after a visit it is the checked stored kind.
    let mut kinds = HashMap::new();
    let mismatch = || Error::corrupt("object type disagrees with traversal input");
    let links = |id, visited: &HashSet<Id<H>>, queued: &mut Option<HashSet<Id<H>>>, pending: &mut Vec<Id<H>>| {
        let index_tree = incremental.is_some_and(|selection| selection.index_trees.contains(&id));
        if let Some(selection) = incremental
            && !index_tree
            && let Some(graph) = &selection.graph
            && (selection.packed)(&id)?
            && graph.repack_parents(id, pending)
        {
            return Ok(());
        }
        let kind = if strict {
            let packed = reader.packed_link_kind(&id);
            let kind = reader.read_links(&id, &mut bytes)?;
            if let Some(expected) = packed.or_else(|| kinds.insert(id, kind)) {
                walk::checked_kind(expected as u8, Ok(kind as u8), mismatch)?;
            }
            kind
        } else if retained {
            reader.read_links(&id, &mut bytes)?
        } else {
            let kind = reader.header(&id)?.0;
            if walk::has_links(kind == ObjectKind::Blob) {
                walk::checked_kind(kind as u8, reader.read(&id, &mut bytes).map(|actual| actual as u8), mismatch)?;
            }
            kind
        };
        if index_tree {
            walk::checked_kind(ObjectKind::Tree as u8, Ok(kind as u8), || {
                Error::corrupt("object type disagrees with index")
            })?;
        }
        if walk::has_links(kind == ObjectKind::Blob) {
            let parents_only = kind == ObjectKind::Commit
                && match incremental {
                    Some(selection) => (selection.packed)(&id)?,
                    None => false,
                };
            let promisor = boundaries.is_some_and(|b| b.promisor.contains(&id));
            let shallow = kind == ObjectKind::Commit && boundaries.is_some_and(|b| b.shallow.contains(&id));
            let mut error = None;
            let mut edge = |child, expected| {
                if error.is_some()
                    || walk::commit_edge(kind == ObjectKind::Commit, parents_only && expected == ObjectKind::Tree)
                {
                    return false;
                }
                // A boundary excuses a missing edge, never a locally stored dependency.
                if promisor || shallow && expected == ObjectKind::Commit {
                    match store.contains(&child) {
                        Ok(true) => (),
                        Ok(false) => return false,
                        Err(err) => error = Some(err),
                    }
                }
                if let Some((kind, read)) = reader.packed_link_state(&child) {
                    if let Err(err) = walk::checked_kind(expected as u8, Ok(kind as u8), mismatch) {
                        error = Some(err);
                        return false;
                    }
                    if whole_pack || read {
                        return true;
                    }
                } else if strict {
                    use std::collections::hash_map::Entry;
                    let check = match kinds.entry(child) {
                        Entry::Occupied(kind) => walk::checked_kind(expected as u8, Ok(*kind.get() as u8), mismatch),
                        Entry::Vacant(slot) => {
                            let check = if visited.contains(&child) {
                                // A previous walk did not leave its kind table behind.
                                walk::checked_kind(
                                    expected as u8,
                                    reader.link_kind(&child).map(|actual| actual as u8),
                                    mismatch,
                                )
                            } else {
                                Ok(())
                            };
                            slot.insert(expected);
                            check
                        }
                    };
                    if let Err(err) = check {
                        error = Some(err);
                        return false;
                    }
                }
                if visited.contains(&child) {
                    return true;
                }
                if let Some(selection) = incremental
                    && kind == ObjectKind::Tree
                    && expected == ObjectKind::Blob
                {
                    match (selection.packed)(&child) {
                        Ok(true) => return true,
                        Ok(false) => (),
                        Err(err) => {
                            error = Some(err);
                            return false;
                        }
                    }
                }
                if queued.as_mut().is_none_or(|queued| queued.insert(child)) {
                    pending.push(child);
                }
                false
            };
            if kind == ObjectKind::Tree
                && !promisor
                && let Some(names) = &mut names
            {
                use crate::pack_objects::name_hash;
                let prefix = names.get(&id).copied().unwrap_or_default();
                runs.scan(&bytes, |row| {
                    let kind = match row.item.mode {
                        0o160000 => return Ok(true),
                        fori_diff::DIRECTORY => ObjectKind::Tree,
                        _ => ObjectKind::Blob,
                    };
                    names.entry(row.item.id).or_insert_with(|| {
                        let hash = name_hash(prefix, row.name);
                        if kind == ObjectKind::Tree { name_hash(hash, b"/") } else { hash }
                    });
                    Ok(edge(row.item.id, kind))
                })?;
            } else if kind == ObjectKind::Tree && strict && !promisor {
                runs.scan(&bytes, |row| {
                    Ok(match row.item.mode {
                        0o160000 => true,
                        fori_diff::DIRECTORY => edge(row.item.id, ObjectKind::Tree),
                        _ => edge(row.item.id, ObjectKind::Blob),
                    })
                })?;
            } else {
                fsck::links(kind, &bytes, false, |child, expected| {
                    edge(child, expected);
                })?;
            }
            if let Some(err) = error {
                return Err(err);
            }
        }
        Ok(())
    };
    let mut work = Walk { seen, order: Vec::new(), queued, links };
    walk::drain(pending, &mut work)?;
    let order = work.order;
    runs.trace("stored-links");
    reader.check_link_pack()?;
    if let Some(receipt) = receipt {
        *receipt = reader.completed_link_pack();
    }
    Ok(order)
}

struct Options<'a> {
    expiry: u64,
    dry: bool,
    verbose: bool,
    tips: Vec<&'a [u8]>,
}

fn zoned_expiry(value: &[u8]) -> Result<u64> {
    let unsupported = || Error::unsupported("zoned expiry date");
    let (clock, zone) = value.split_at_checked(19).ok_or_else(unsupported)?;
    // Git falls back to approximate dates outside its calendar range. Never
    // let a wider parser authorize deletion or infer the local time zone.
    if !matches!(clock, [_, _, _, _, b'-', _, _, b'-', _, _, b'T' | b' ', _, _, b':', _, _, b':', _, _])
        || &clock[..4] < b"1970".as_slice()
        || &clock[..4] > b"2099".as_slice()
        || &clock[17..] == b"60"
    {
        return Err(unsupported());
    }
    let zone = zone.strip_prefix(b" ").unwrap_or(zone);
    // Git reserves offset -1 minute for an unspecified zone.
    match zone {
        b"-0001" | b"-00:01" => return Err(unsupported()),
        b"Z" => (),
        [b'+' | b'-', _, _, _, _] | [b'+' | b'-', _, _, b':', _, _] if &zone[1..3] < b"24".as_slice() => (),
        _ => return Err(unsupported()),
    }
    let text = |s| std::str::from_utf8(s).map_err(|_| unsupported());
    let normalized = format!("{}{}", text(clock)?, text(zone)?);
    let stamp = normalized.parse::<jiff::Timestamp>().map_err(|_| unsupported())?;
    match stamp.as_second() {
        seconds @ 0..=4_102_444_799 => Ok(seconds as u64),
        _ => Err(unsupported()),
    }
}

// Only an exact object-header date bypasses Git's 1970–2099 calendar conversion.
// Short numbers go through approxidate, not seconds since the epoch.
pub(super) fn expiry_timestamp(value: &[u8]) -> Result<Option<u64>> {
    if value.get(4) == Some(&b'-') && matches!(value.get(10), Some(b'T' | b' ')) {
        return zoned_expiry(value).map(Some);
    }
    let invalid = || Error::invalid("invalid expiry timestamp");
    let raw = value.strip_prefix(b"@").unwrap_or(value);
    let (digits, zone) = match raw.iter().position(|&c| c == b' ') {
        Some(i) => match &raw[i + 1..] {
            [b'+' | b'-', offset @ ..] if offset.len() == 4 && offset.iter().all(u8::is_ascii_digit) => {
                (&raw[..i], true)
            }
            _ => return Ok(None),
        },
        None => (raw, false),
    };
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return Ok(None);
    }
    let stamp = std::str::from_utf8(digits).ok().and_then(|s| s.parse::<u64>().ok()).ok_or_else(invalid)?;
    match stamp {
        u64::MAX => Err(invalid()),
        _ if zone && value.starts_with(b"@") => Ok(Some(stamp)),
        100_000_000..=4_102_444_799 => Ok(Some(stamp)),
        0..100_000_000 => Err(Error::unsupported("approximate numeric expiry date")),
        _ => Err(invalid()),
    }
}

fn expiry_quantity(word: &[u8]) -> Result<u64> {
    // A timestamp can win over the unit even after earlier quantities.
    match std::str::from_utf8(word).ok().and_then(|s| s.parse::<u64>().ok()) {
        Some(n @ 0..100_000_000) => Ok(n),
        _ => Err(Error::unsupported("expiry quantity")),
    }
}

fn age_separator(c: &u8) -> bool {
    matches!(c, b'.' | b' ')
}

fn age_words(raw: &[u8]) -> impl Iterator<Item = &[u8]> {
    raw.split(age_separator).filter(|w| !w.is_empty())
}

fn scale(unit: &[u8]) -> Option<u64> {
    let mut lower = [0; 7];
    let word = lower.get_mut(..unit.len())?;
    word.copy_from_slice(unit);
    word.make_ascii_lowercase();
    fori_repo::unit_seconds(word.strip_suffix(b"s").unwrap_or(word))
}

fn age_quantity(word: &[u8]) -> Result<u64> {
    if word.iter().all(u8::is_ascii_digit) {
        if word.len() > 2 && word.starts_with(b"0") {
            return Err(Error::unsupported("padded expiry quantity"));
        }
        return expiry_quantity(word);
    }
    const NAMES: [&[u8]; 10] =
        [b"one", b"two", b"three", b"four", b"five", b"six", b"seven", b"eight", b"nine", b"ten"];
    if word.eq_ignore_ascii_case(b"last") {
        return Ok(1);
    }
    NAMES
        .iter()
        .position(|name| word.eq_ignore_ascii_case(name))
        .map(|i| i as u64 + 1)
        .ok_or_else(|| Error::unsupported("expiry quantity"))
}

// Git uses its test clock only in approxidate, not for default log retention or absolute dates.
pub(super) fn relative_clock(now: u64) -> Result<u64> {
    let Some(value) = std::env::var_os("GIT_TEST_DATE_NOW") else { return Ok(now) };
    // Git reads this as a signed int. Never wrap an out-of-range clock into a destructive cutoff.
    value
        .to_str()
        .and_then(|s| s.parse::<i32>().ok())
        .and_then(|n| n.try_into().ok())
        .ok_or_else(|| Error::invalid("invalid relative date clock"))
}

pub(super) fn relative_now() -> Result<u64> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| Error::invalid("system time"))?;
    relative_clock(now.as_secs())
}

// Git tries an absolute date before approxidate. A compact clock can combine
// with a compact date or with three separate calendar fields across units.
pub(super) fn fixed_age(raw: &[u8], option: Option<&str>, with_clock: bool) -> Result<u64> {
    if raw.eq_ignore_ascii_case(b"yesterday") {
        return Ok(86400);
    }
    let unsupported = || Error::unsupported("relative expiry date");
    let mut words = age_words(raw);
    let mut age = 0u64;
    let mut fields = 0usize;
    let mut clock = false;
    let mut calendar = false;
    let mut numbers = 0;
    while let Some(word) = words.next() {
        if word.eq_ignore_ascii_case(b"ago") {
            if words.next().is_some() {
                return Err(unsupported());
            }
            break;
        }
        if fields != 0
            && let Some(option) = option
            && word.len() >= 10
            && !word.starts_with(b"0")
            && word.iter().all(u8::is_ascii_digit)
            && std::str::from_utf8(word).ok().and_then(|s| s.parse::<i32>().ok()).is_none()
        {
            return Err(Error::invalid(format!(
                "invalid timestamp '{}' given to '--{option}'",
                String::from_utf8_lossy(raw)
            )));
        }
        let n = age_quantity(word)?;
        // With a trailing clock Git can parse three numeric quantities as
        // day, month and year, ignoring the intervening unit names.
        if with_clock {
            numbers += usize::from(word[0].is_ascii_digit());
            if n == 0 || word.len() > 5 || numbers > 2 {
                return Err(unsupported());
            }
        }
        let scale = words.next().and_then(scale).ok_or_else(unsupported)?;
        age = age.checked_add(n * scale).ok_or_else(unsupported)?;
        fields += 1;
        clock |= word.len() == 6;
        calendar |= word.len() == 8;
    }
    if fields == 0 || (clock && (calendar || fields >= 4)) {
        return Err(unsupported());
    }
    Ok(age)
}

enum Calendar {
    Elapsed(u64),
    Months { count: u64, time: Option<jiff::civil::Time> },
    Date(jiff::civil::Date),
    Clock { time: jiff::civil::Time, recent: bool },
    Weekday { day: i8, count: u64, leading: Option<jiff::civil::Time> },
}

fn date_only(raw: &[u8]) -> Result<Option<Calendar>> {
    if raw.len() != 10 || !raw.iter().all(|c| c.is_ascii_digit() || matches!(c, b'-' | b'/' | b'.')) {
        return Ok(None);
    }
    // Git prefers month first for slashes and dashes, but day first for dots.
    let format = match (raw[2], raw[4], raw[5], raw[7]) {
        (_, b'-', _, b'-') => "%Y-%m-%d",
        (b'-', _, b'-', _) => "%m-%d-%Y",
        (b'/', _, b'/', _) => "%m/%d/%Y",
        (b'.', _, b'.', _) => "%d.%m.%Y",
        _ => return Ok(None),
    };
    let invalid = || Error::unsupported("calendar expiry date");
    let date = jiff::civil::Date::strptime(format, raw).map_err(|_| invalid())?;
    if !(1970..=2099).contains(&date.year()) || date.strftime(format).to_string().as_bytes() != raw {
        return Err(invalid());
    }
    Ok(Some(Calendar::Date(date)))
}

fn wall_clock(raw: &[u8], bare: bool) -> Option<Calendar> {
    use jiff::civil::Time;
    if raw.eq_ignore_ascii_case(b"midnight") || (bare && raw.eq_ignore_ascii_case(b"today")) {
        return Some(Calendar::Clock { time: Time::MIN, recent: false });
    }
    for (name, hour) in [(b"noon".as_slice(), 12), (b"tea", 17)] {
        if raw.eq_ignore_ascii_case(name) {
            return Some(Calendar::Clock { time: Time::new(hour, 0, 0, 0).ok()?, recent: bare });
        }
    }
    let (digits, suffix) = raw.split_at(raw.len().saturating_sub(2));
    let pm = suffix.eq_ignore_ascii_case(b"pm");
    let meridiem = pm || suffix.eq_ignore_ascii_case(b"am");
    let clock = if meridiem { digits.strip_suffix(b" ").unwrap_or(digits) } else { raw };
    let mut fields = clock.split(|&c| c == b':');
    let number = |part: &[u8]| {
        if part.len() != 2 || !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        Some(((part[0] - b'0') * 10 + (part[1] - b'0')) as i8)
    };
    let mut hour = match fields.next()? {
        [h @ b'0'..=b'9'] => (h - b'0') as i8,
        part => number(part)?,
    };
    if meridiem {
        if !(1..=12).contains(&hour) {
            return None;
        }
        hour = hour % 12 + if pm { 12 } else { 0 };
    }
    let minute = match fields.next() {
        Some(part) => number(part)?,
        None if meridiem => 0,
        None => return None,
    };
    let second = match fields.next() {
        Some(part) => number(part)?,
        None => 0,
    };
    if fields.next().is_some() {
        return None;
    }
    Some(Calendar::Clock { time: Time::new(hour, minute, second, 0).ok()?, recent: false })
}

fn age_clock(raw: &[u8]) -> Option<(&[u8], jiff::civil::Time)> {
    // A separated AM/PM belongs to the clock, not to the age.
    let mut split = raw.iter().rposition(age_separator)?;
    let suffix = &raw[split + 1..];
    if suffix.eq_ignore_ascii_case(b"am") || suffix.eq_ignore_ascii_case(b"pm") {
        split = raw[..split].iter().rposition(age_separator)?;
    }
    let Calendar::Clock { time, .. } = wall_clock(&raw[split + 1..], false)? else { return None };
    let age = &raw[..split];
    if age.split(age_separator).any(|field| field.is_empty()) {
        return None;
    }
    Some((age, time))
}

fn clock_age(raw: &[u8]) -> Option<(jiff::civil::Time, bool, &[u8])> {
    // Require a space here: a dot after a clock can introduce fractional seconds.
    let mut split = raw.iter().position(|&c| c == b' ')?;
    let rest = &raw[split + 1..];
    if rest.get(..3).is_some_and(|s| s.eq_ignore_ascii_case(b"am ") || s.eq_ignore_ascii_case(b"pm ")) {
        split += 3;
    }
    let prefix = &raw[..split];
    if prefix.eq_ignore_ascii_case(b"today") {
        return None;
    }
    let Calendar::Clock { time, recent } = wall_clock(prefix, true)? else { return None };
    let duration = &raw[split + 1..];
    if duration.split(age_separator).any(|field| field.is_empty()) {
        return None;
    }
    Some((time, recent, duration))
}

fn weekday(unit: &[u8]) -> Option<i8> {
    const DAYS: [&[u8]; 7] = [b"Sunday", b"Monday", b"Tuesday", b"Wednesday", b"Thursday", b"Friday", b"Saturday"];
    let name = unit.strip_suffix(b"s").or_else(|| unit.strip_suffix(b"S")).unwrap_or(unit);
    DAYS.iter()
        .position(|day| unit.eq_ignore_ascii_case(&day[..3]) || name.eq_ignore_ascii_case(day))
        .map(|day| day as i8)
}

fn calendar_cutoff(now: u64, calendar: Calendar) -> Result<u64> {
    let invalid = || Error::unsupported("calendar expiry");
    let zone = fori_repo::local_zone();
    let stamp = jiff::Timestamp::from_second(i64::try_from(now).map_err(|_| invalid())?).map_err(|_| invalid())?;
    let local = stamp.to_zoned_datetime(zone.clone()).datetime();
    let mut back = 0;
    let then = match calendar {
        Calendar::Elapsed(seconds) => return now.checked_sub(seconds).ok_or_else(invalid),
        Calendar::Clock { time, recent } => {
            // A bare noon or tea before that hour means today's clock minus
            // exactly 24 hours. A numeric clock can instead be in the future.
            if recent && local.hour() < time.hour() {
                back = 86400;
            }
            local.date().to_datetime(time)
        }
        Calendar::Date(date) => {
            if date > local.date() {
                return Err(invalid());
            }
            date.to_datetime(local.time())
        }
        Calendar::Weekday { day, count, leading } => {
            // The first occurrence is strictly earlier, in 24-hour steps even across DST.
            let previous = (local.weekday().to_sunday_zero_offset() - day - 1).rem_euclid(7) + 1;
            let days = count.checked_sub(1).ok_or_else(invalid)? * 7 + previous as u64;
            if days > i32::MAX as u64 / 86400 {
                return Err(invalid());
            }
            back = days * 86400;
            // Count from the original weekday even if applying the leading
            // clock with the starting DST flag normalizes into another day.
            let Some(time) = leading else { return now.checked_sub(back).ok_or_else(invalid) };
            local.date().to_datetime(time)
        }
        Calendar::Months { count, time } => {
            // Normalize excess days like mktime: March 31 minus one month can land in March.
            // Git sets the clock before resolving the new month with the starting DST flag.
            let months = i64::try_from(count).map_err(|_| invalid())?;
            let span = jiff::Span::new().try_months(months).map_err(|_| invalid())?;
            local
                .date()
                .to_datetime(time.unwrap_or(local.time()))
                .with()
                .day(1)
                .build()
                .and_then(|first| first.checked_sub(span))
                .and_then(|first| first.checked_add(jiff::Span::new().days(local.day() - 1)))
                .map_err(|_| invalid())?
        }
    };
    // Git carries tm_isdst from the starting clock. Only infer an ordinary one-hour
    // seasonal change; refuse gaps, folds and changes to the standard offset.
    let target = zone.to_ambiguous_timestamp(then).unambiguous().map_err(|_| invalid())?;
    let source = zone.to_offset_info(stamp);
    let dest = zone.to_offset_info(target);
    let standard =
        |info: &jiff::tz::TimeZoneOffsetInfo<'_>| info.offset().seconds() - 3600 * i32::from(info.dst().is_dst());
    if standard(&source) != standard(&dest) {
        return Err(invalid());
    }
    let cutoff = source.offset().to_timestamp(then).map_err(|_| invalid())?;
    u64::try_from(cutoff.as_second()).ok().and_then(|stamp| stamp.checked_sub(back)).ok_or_else(invalid)
}

fn months_per_unit(unit: &[u8]) -> Option<u64> {
    if unit.eq_ignore_ascii_case(b"month") || unit.eq_ignore_ascii_case(b"months") {
        Some(1)
    } else if unit.eq_ignore_ascii_case(b"year") || unit.eq_ignore_ascii_case(b"years") {
        Some(12)
    } else {
        None
    }
}

pub(super) fn relative_cutoff(
    raw: &[u8],
    now: impl FnOnce() -> Result<u64>,
    option: Option<&str>,
) -> Result<Option<u64>> {
    if let Some(date) = date_only(raw)? {
        return calendar_cutoff(now()?, date).map(Some);
    }
    if let Some(clock) = wall_clock(raw, true) {
        return calendar_cutoff(now()?, clock).map(Some);
    }
    let first = age_words(raw).next().unwrap_or_default();
    if (first.eq_ignore_ascii_case(b"today") || first.eq_ignore_ascii_case(b"yesterday"))
        && let Some(rest) = raw.strip_prefix(first).and_then(|tail| tail.strip_prefix(b" "))
        && let Some(clock) = wall_clock(rest, false)
    {
        // Git resolves the day first, then applies the clock to that local instant.
        let anchor = if first.eq_ignore_ascii_case(b"today") {
            calendar_cutoff(now()?, Calendar::Clock { time: jiff::civil::Time::MIN, recent: false })?
        } else {
            now()?.checked_sub(86400).ok_or_else(|| Error::unsupported("relative expiry date"))?
        };
        return calendar_cutoff(anchor, clock).map(Some);
    }
    let (leading, recent, raw) = match clock_age(raw) {
        Some((time, recent, duration)) => (Some(time), recent, duration),
        None => (None, false, raw),
    };
    let (duration, time) = age_clock(raw).unzip();
    if leading.is_some() && time.is_some() {
        return Err(Error::unsupported("multiple expiry clocks"));
    }
    let duration = duration.unwrap_or(raw);
    let after_elapsed = |anchor| match time {
        Some(time) => calendar_cutoff(anchor, Calendar::Clock { time, recent: false }).map(Some),
        None => Ok(Some(anchor)),
    };
    let mut words = age_words(duration);
    let amount = words.next().unwrap_or_default();
    let unit = words.next().unwrap_or_default();
    let months = months_per_unit(unit);
    if let (Some(second), Some(other)) = (words.next(), words.next())
        && (months_per_unit(other).is_some() || (months.is_some() && scale(other).is_some()))
    {
        let invalid = || Error::unsupported("compound calendar expiry");
        if words.next().is_some_and(|word| !word.eq_ignore_ascii_case(b"ago")) || words.next().is_some() {
            return Err(invalid());
        }
        let step = |word: &[u8], unit: &[u8], time| {
            let n = age_quantity(word)?;
            // Compact clocks and dates can take precedence over the units.
            if n == 0 || word.len() > 5 {
                return Err(invalid());
            }
            match months_per_unit(unit) {
                Some(months) => Ok(Calendar::Months { count: n * months, time }),
                None => Ok(Calendar::Elapsed(n * scale(unit).ok_or_else(invalid)?)),
            }
        };
        let first = step(amount, unit, None)?;
        let second = step(second, other, time)?;
        // Only a calendar step normalizes a leading noon or tea before subtraction.
        let start = match leading {
            Some(time) => calendar_cutoff(now()?, Calendar::Clock { time, recent: recent && months.is_some() })?,
            None => now()?,
        };
        // A final month carries the clock through normalization. A duration
        // resolves to an instant first, so its trailing clock uses the new offset.
        let anchor = calendar_cutoff(start, first)?;
        let elapsed = matches!(second, Calendar::Elapsed(_));
        let end = calendar_cutoff(anchor, second)?;
        return if elapsed { after_elapsed(end) } else { Ok(Some(end)) };
    }
    if raw.eq_ignore_ascii_case(b"yesterday") || scale(unit).is_some() {
        if let Some(time) = leading {
            let age = fixed_age(raw, option, true)?;
            let anchor = calendar_cutoff(now()?, Calendar::Clock { time, recent: false })?;
            return anchor.checked_sub(age).map(Some).ok_or_else(|| Error::unsupported("relative expiry date"));
        }
        let age = fixed_age(duration, option, time.is_some())?;
        let anchor = now()?.checked_sub(age).ok_or_else(|| Error::unsupported("relative expiry date"))?;
        return after_elapsed(anchor);
    }
    let day = weekday(unit);
    if months.is_none() && day.is_none() {
        return if leading.is_some() { Err(Error::unsupported("relative expiry date")) } else { Ok(None) };
    }
    let count = age_quantity(amount)?;
    if (leading.is_some() || time.is_some()) && (count == 0 || amount.len() > 5) {
        return Err(Error::unsupported("calendar age with clock"));
    }
    let mut tail = age_words(duration).skip(2);
    if tail.next().is_some_and(|word| !word.eq_ignore_ascii_case(b"ago")) || tail.next().is_some() {
        return Err(Error::unsupported("compound calendar expiry"));
    }
    if let Some(day) = day {
        // Weekdays, unlike months, resolve to an instant before Git sets the clock.
        let anchor = calendar_cutoff(now()?, Calendar::Weekday { day, count, leading })?;
        return after_elapsed(anchor);
    }
    // Git normalizes the clock before month arithmetic. Unlike an elapsed
    // subtraction, this uses the previous noon or tea if it is still ahead.
    let anchor = match leading {
        Some(time) => calendar_cutoff(now()?, Calendar::Clock { time, recent })?,
        None => now()?,
    };
    let count = count * months.ok_or_else(|| Error::unsupported("calendar unit"))?;
    calendar_cutoff(anchor, Calendar::Months { count, time }).map(Some)
}

// Do not extend the shared worktree or index cleanup grammar with compound ages.
pub(super) fn collection_cutoff(value: &[u8]) -> Result<u64> {
    collection_cutoff_at(value, relative_now)
}

pub(super) fn collection_cutoff_at(value: &[u8], now: impl FnOnce() -> Result<u64>) -> Result<u64> {
    match relative_cutoff(value, now, None)? {
        Some(stamp) => Ok(stamp),
        None => cutoff(value),
    }
}

// Other consumers (including shared-index cleanup) have separate config rules.
// Only accept additional timestamp forms at explicit collection boundaries.
pub(super) fn cutoff(value: &[u8]) -> Result<u64> {
    match expiry_timestamp(value)? {
        Some(stamp) => Ok(stamp),
        None => expiry(value),
    }
}

pub(super) fn expiry(value: &[u8]) -> Result<u64> {
    match value {
        b"now" | b"all" => return Ok(u64::MAX),
        b"never" | b"false" => return Ok(0),
        _ => (),
    }
    if value.starts_with(b"@") && !value.contains(&b' ') {
        return expiry_timestamp(value)?.ok_or_else(|| Error::invalid("invalid expiry date"));
    }
    let value = std::str::from_utf8(value).map_err(|_| Error::invalid("invalid expiry date"))?;
    if value.contains('-') {
        let invalid = || Error::unsupported("expiry date");
        let date = jiff::civil::Date::strptime("%m-%d-%Y", value).map_err(|_| invalid())?;
        // Date-only expiry keeps the current local clock, not midnight.
        let zone = fori_repo::local_zone();
        let now = jiff::Timestamp::now().to_zoned_datetime(zone);
        if date.year() < 1970 || date > now.date() || date.strftime("%m-%d-%Y").to_string() != value {
            return Err(invalid());
        }
        let cutoff = now.with().date(date).build().map_err(|_| invalid())?;
        return u64::try_from(cutoff.timestamp().as_second()).map_err(|_| invalid());
    }
    let mut words = value.split(['.', ' ']).filter(|w| !w.is_empty());
    let n = expiry_quantity(words.next().unwrap_or_default().as_bytes())?;
    let unit = words.next().ok_or_else(|| Error::unsupported("expiry date"))?;
    let unit = unit.strip_suffix('s').unwrap_or(unit);
    if words.next().is_some_and(|word| word != "ago") || words.next().is_some() {
        return Err(Error::unsupported("expiry date"));
    }
    if unit == "month" {
        let invalid = || Error::unsupported("calendar expiry");
        let zone = fori_repo::local_zone();
        let now = jiff::Timestamp::now().to_zoned_datetime(zone);
        // Normalize overflow days like mktime rather than clamping to month end.
        let months = jiff::Span::new().try_months(i64::try_from(n).map_err(|_| invalid())?).map_err(|_| invalid())?;
        let first = now.with().day(1).build().map_err(|_| invalid())?;
        let day = jiff::Span::new().days(now.day() - 1);
        let cutoff = first.checked_sub(months).and_then(|t| t.checked_add(day)).map_err(|_| invalid())?;
        return Ok(cutoff.timestamp().as_second().max(0) as u64);
    }
    let scale = fori_repo::unit_seconds(unit.as_bytes()).ok_or_else(|| Error::unsupported("expiry date"))?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| Error::invalid("system time"))?;
    Ok(now.as_secs().saturating_sub(n.saturating_mul(scale)))
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options { expiry: u64::MAX, dry: false, verbose: false, tips: Vec::new() };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--" | b"--end-of-options" => {
                opts.tips.extend(args.map(|s| s.as_bytes()));
                break;
            }
            b"--dry-run" => opts.dry = true,
            b"--no-dry-run" => opts.dry = false,
            b"--verbose" => opts.verbose = true,
            b"--no-verbose" => opts.verbose = false,
            b"--progress" | b"--no-progress" => (),
            // Never fetch promised links. Protect all locally present descendants.
            b"--exclude-promisor-objects" | b"--no-exclude-promisor-objects" => (),
            b"--no-expire" => opts.expiry = 0,
            b"--expire" => {
                let Some(value) = args.next() else {
                    let _ = crate::maintenance::report(format_args!("error: option `expire' requires a value"));
                    return Ok(ExitStatus::Usage);
                };
                opts.expiry = collection_cutoff(value.as_bytes())?;
            }
            value if value.starts_with(b"--expire=") => {
                opts.expiry = collection_cutoff(value.strip_prefix(b"--expire=").unwrap_or_default())?
            }
            b"-" => return Ok(ExitStatus::Usage),
            [b'-', flags @ ..] => {
                for flag in flags {
                    match flag {
                        b'n' => opts.dry = true,
                        b'v' => opts.verbose = true,
                        _ => return Ok(ExitStatus::Usage),
                    }
                }
            }
            value => opts.tips.push(value),
        }
    }
    crate::gc::check_settings(ctx)?;
    standalone_layout(ctx)?;
    let (dry, report) = (opts.dry, opts.dry || opts.verbose);
    // Without an age cutoff a temporary file could still be in use.
    let temporary = if opts.expiry == u64::MAX {
        Vec::new()
    } else {
        crate::gc::stale_temporaries(&ctx.repo.layout.objects_dir, opts.expiry)?
    };
    let status = match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, opts, None)?,
        Format::Sha256 => execute::<Sha256>(ctx, opts, None)?,
    };
    if status == ExitStatus::Success {
        for item in temporary {
            item.prune(ctx, dry, report)?;
        }
    }
    Ok(status)
}

pub(super) fn check_layout(ctx: &Context<'_>, use_recent: bool) -> Result<()> {
    check_repack_layout(ctx, use_recent)?;
    if sequencing(ctx)? {
        return Err(Error::unsupported("prune with special reachability"));
    }
    Ok(())
}

pub(super) fn check_repack_layout(ctx: &Context<'_>, use_recent: bool) -> Result<()> {
    let layout = &ctx.repo.layout;
    if layout.precious_objects {
        return Err(Error::invalid("cannot prune in a precious-objects repo"));
    }
    if (!use_recent && ctx.repo.config.raw("gc.recentobjectshook").is_some()) || incomplete_history(ctx)? {
        return Err(Error::unsupported("prune with special reachability"));
    }
    Ok(())
}

pub(super) fn incomplete_history(ctx: &Context<'_>) -> Result<bool> {
    Ok(fsck::has_promisor(ctx)? || Stamp::get(&ctx.repo.layout.common_dir.join("shallow"))?.is_some())
}

pub(super) fn check_promisor<H: HashKind>(ctx: &Context<'_>) -> Result<bool> {
    if !fsck::has_promisor(ctx)? {
        return Ok(false);
    }
    for pack in prune_packed::catalogs::<H>(&ctx.repo.layout.objects_dir.join("pack"))? {
        if Stamp::get(&pack.path.with_extension("promisor"))?.is_some() {
            return Ok(true);
        }
    }
    Err(Error::unsupported("promisor configuration without a marked pack"))
}

pub(super) fn standalone_layout(ctx: &Context<'_>) -> Result<()> {
    if ctx.repo.layout.precious_objects || sequencing(ctx)? {
        return Err(Error::unsupported("prune with protected objects"));
    }
    Ok(())
}

pub(super) fn sequencing(ctx: &Context<'_>) -> Result<bool> {
    let layout = &ctx.repo.layout;
    // A sequencer todo may contain abbreviated IDs. Do not prune based on
    // an incomplete reconstruction of those operations.
    for dir in fsck::worktrees(layout)? {
        for name in ["rebase-merge", "rebase-apply", "sequencer"] {
            if dir.join(name).try_exists().map_err(|e| Error::io("stat operation", &dir, e))? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

// Unlike a hooks-directory event, this is a multivalued configuration
// command whose stdout is a list of roots. Fail before any expiration.
pub(super) fn recent<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>) -> Result<Vec<Id<H>>> {
    let mut ids = Vec::new();
    for (_, key, value) in ctx.repo.config.entries() {
        if key != b"gc.recentobjectshook" {
            continue;
        }
        let script = value.filter(|v| !v.is_empty()).ok_or_else(|| Error::invalid("empty gc.recentObjectsHook"))?;
        let mut cmd = std::process::Command::new("/bin/sh");
        ctx.repo.child_env(&mut cmd);
        let layout = &ctx.repo.layout;
        cmd.current_dir(layout.worktree.as_ref().unwrap_or(&layout.git_dir)).arg("-c").arg(OsStr::from_bytes(script));
        let output = fori_core::child::capture(cmd, &[])?;
        io::stderr().write_all(&output.stderr).map_err(|e| Error::io("report hook", "stderr", e))?;
        if !output.status.success() {
            return Err(Error::invalid("unable to enumerate additional recent objects"));
        }
        for line in output.stdout.split_inclusive(|&b| b == b'\n') {
            let line = line.strip_suffix(b"\n").unwrap_or(line);
            let id = Id::parse(line.strip_suffix(b"\r").unwrap_or(line))?;
            // The hook supplements ages for stored objects; an absent ID is
            // not a root, just as it would not appear in the object inventory.
            if store.contains(&id)? {
                ids.push(id);
            }
        }
    }
    Ok(ids)
}

// A prepared update can already have validated its target without publishing
// a ref or reflog entry. Its reservation, not the draft contents, is the signal.
fn ref_drafts(ctx: &Context<'_>) -> Result<Vec<PathBuf>> {
    let layout = &ctx.repo.layout;
    let mut found = Vec::new();
    let mut pending = Vec::new();
    for dir in fsck::worktrees(layout)? {
        match layout.ref_storage {
            fori_repo::RefStorage::Reftable => {
                let lock = dir.join("reftable/tables.list.lock");
                if Stamp::get(&lock)?.is_some() {
                    found.push(lock);
                }
            }
            fori_repo::RefStorage::Files => {
                // A single replay can publish its operation head without a sequencer directory.
                for lock in
                    ["HEAD.lock", "packed-refs.lock", "CHERRY_PICK_HEAD.lock", "REVERT_HEAD.lock", "REBASE_HEAD.lock"]
                {
                    let lock = dir.join(lock);
                    if Stamp::get(&lock)?.is_some() {
                        found.push(lock);
                    }
                }
                pending.push(dir.join("refs"));
            }
        }
    }
    while let Some(dir) = pending.pop() {
        match dir.symlink_metadata() {
            Ok(meta) if meta.is_dir() => (),
            Ok(_) => return Err(Error::invalid("invalid refs directory during prune")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io("stat", dir, e)),
        }
        for entry in fs::read_dir(&dir).map_err(|e| Error::io("list refs", &dir, e))? {
            let entry = entry.map_err(|e| Error::io("list refs", &dir, e))?;
            if entry.file_name().as_bytes().ends_with(b".lock") {
                found.push(entry.path());
            }
            if entry.file_type().map_err(|e| Error::io("stat ref", entry.path(), e))?.is_dir() {
                pending.push(entry.path());
            }
        }
    }
    Ok(found)
}

fn index_paths(ctx: &Context<'_>) -> Result<Vec<PathBuf>> {
    let layout = &ctx.repo.layout;
    let mut paths = fsck::worktrees(layout)?;
    for path in &mut paths {
        path.push("index");
    }
    paths.push(layout.index_file.clone());
    paths.sort_unstable();
    paths.dedup();
    Ok(paths)
}

fn published_indexes(ctx: &Context<'_>) -> Result<Vec<(PathBuf, Option<Stamp>)>> {
    index_paths(ctx)?.into_iter().map(|path| Stamp::get(&path).map(|stamp| (path, stamp))).collect()
}

// A writer can have stored blobs that only its unpublished index mentions.
// Don't parse its draft: it can still be empty or partially written.
fn index_generations(ctx: &Context<'_>) -> Result<()> {
    let layout = &ctx.repo.layout;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    index_paths(ctx)?.into_iter().try_for_each(|path| {
        let mut lock = path.as_os_str().to_owned();
        lock.push(".lock");
        let foreign = path != layout.index_file && path.parent() != Some(layout.git_dir.as_path());
        wait_index_lock(Path::new(&lock), foreign.then_some(deadline))
    })
}

fn wait_index_lock(path: &Path, deadline: Option<std::time::Instant>) -> Result<()> {
    use std::time::{Duration, Instant};
    while Stamp::get(path)?.is_some() {
        let remaining = deadline.map_or(Duration::ZERO, |end| end.saturating_duration_since(Instant::now()));
        if remaining.is_zero() {
            return Err(Error::invalid(format!("cannot prune while an index is locked: '{}'", path.display())));
        }
        std::thread::sleep(remaining.min(Duration::from_millis(5)));
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn foreign_index_reservation_can_finish_but_is_named_at_timeout() -> Result<()> {
    use std::time::{Duration, Instant};
    let root = crate::effects::claim::Claimed::scratch(None)?;
    let lock = Lock::take(&root.path().join("index"), fori_core::FileMode::Normal)?;
    let path = lock.path().to_owned();
    let error = wait_index_lock(&path, Some(Instant::now() + Duration::from_millis(15)))
        .expect_err("a persistent reservation prevents prune");
    assert!(error.to_string().contains(&path.display().to_string()));
    std::thread::scope(|s| {
        s.spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            drop(lock);
        });
        wait_index_lock(&path, Some(Instant::now() + Duration::from_secs(1)))
    })
}

// Bound GC's later loose scan to the files present before repacking, plus
// copies GC itself had to materialize. In particular, --prune=now must not
// sweep new loose objects written during an expensive pack construction.
pub(super) struct Horizon<H: HashKind> {
    pub(super) shallow: Option<Stamp>,
    pub(super) pack: Option<ReadPack<H>>,
    files: HashMap<Id<H>, Stamp>,
    recent: Vec<Id<H>>,
    archive: Option<PathBuf>,
}
impl<H: HashKind> Horizon<H> {
    pub(super) fn empty() -> Self {
        Self { files: HashMap::new(), recent: Vec::new(), archive: None, shallow: None, pack: None }
    }
    pub(super) fn capture(ctx: &Context<'_>, expiry: u64, archive: Option<PathBuf>) -> Result<Self> {
        let mut result = Self { archive, ..Self::empty() };
        if expiry != 0 {
            index_generations(ctx)?;
            let mut available = Availability::default();
            count_objects::loose_files::<H>(&ctx.repo.layout.objects_dir, |path, id| {
                if let Some(id) = id
                    && let Some(stamp) = Stamp::get(path)?
                    && stamp.older_than_or_equal(expiry)
                    && available.inventory(path)
                {
                    result.files.insert(id, stamp);
                }
                Ok(())
            })?;
            // A writer can stage new objects while the hook is blocked.
            if ctx.repo.config.raw("gc.recentobjectshook").is_some() {
                let store = ctx.objects::<H>()?;
                result.recent = recent(ctx, &store)?;
                mark_recent(&store, result.recent.iter().copied(), &mut HashSet::new())?;
            }
        }
        Ok(result)
    }
    pub(super) fn created(&mut self, id: Id<H>, stamp: Stamp) {
        self.files.entry(id).or_insert(stamp);
    }
    pub(super) fn prune(self, ctx: &mut Context<'_>, expiry: u64) -> Result<ExitStatus> {
        // The preceding repack already pruned verified duplicates. With
        // no expiration candidates, a second scan can only find new writes.
        if self.files.is_empty() {
            return Ok(ExitStatus::Success);
        }
        execute::<H>(ctx, Options { expiry, dry: false, verbose: false, tips: Vec::new() }, Some(self))
    }
}

#[derive(Default)]
struct Availability {
    parent: PathBuf,
    real_dir: bool,
    marker: PathBuf,
}

impl Availability {
    fn unkept(&mut self, path: &Path) -> bool {
        self.marker.clear();
        self.marker.push(path);
        self.marker.set_extension("keep");
        Stamp::get(&self.marker).is_ok_and(|stamp| stamp.is_none())
    }

    fn inventory(&mut self, path: &Path) -> bool {
        let Some(parent) = path.parent() else { return false };
        // Siblings share this planning observation, not permission to delete.
        // Candidate verification and the look after the move still check each name.
        // A .keep beside a loose object is seen when its directory is listed.
        if self.parent != parent {
            self.parent.clear();
            self.parent.push(parent);
            self.real_dir = parent.symlink_metadata().is_ok_and(|m| m.is_dir());
        }
        self.real_dir
    }

    fn current(&mut self, path: &Path) -> Option<fs::Metadata> {
        let dir = path.parent()?.symlink_metadata().ok()?;
        (dir.is_dir() && self.unkept(path)).then_some(dir)
    }
}

// A pack is not retired by prune, so a loose dependency must survive too.
// Return false if an unindexed pack prevents a complete inventory.
fn storage_roots<H: HashKind>(
    store: &ObjectStore<H>,
    possible: &HashMap<Id<H>, Stamp>,
    partial: bool,
    defer_stamp: bool,
    boundaries: &mut Boundaries<H>,
    pending: &mut Roots<Id<H>>,
) -> Result<bool> {
    let root = store.dirs().next().ok_or_else(|| Error::invalid("missing object directory"))?;
    for dir in store.dirs() {
        let pack_dir = dir.join("pack");
        let packs = prune_packed::catalogs::<H>(&pack_dir)?;
        if pack_dir.try_exists().map_err(|e| Error::io("stat", &pack_dir, e))? {
            let known: HashSet<_> = packs.iter().map(|p| &p.path).collect();
            for entry in fs::read_dir(&pack_dir).map_err(|e| Error::io("list packs", &pack_dir, e))? {
                let file = entry.map_err(|e| Error::io("read pack directory", &pack_dir, e))?.path();
                if file.extension().is_some_and(|e| e == "pack") && !known.contains(&file) {
                    return Ok(false);
                }
            }
        }
        for mut pack in packs {
            let promised = partial && Stamp::get(&pack.path.with_extension("promisor"))?.is_some();
            if promised {
                pack.verify()?;
            }
            let mut record = |row| -> Result<()> {
                let id = pack.catalog.id(row)?;
                if promised {
                    boundaries.promisor.insert(id);
                }
                pending.record(Source::Kept, id);
                Ok(())
            };
            // The LIFO worklist can start at the first physical pack entry.
            // An unusable reverse index is no excuse to omit inventory rows.
            if let Ok(order) = pack.catalog.reverse() {
                for &(_, row) in order.iter().rev() {
                    record(row)?;
                }
            } else {
                for row in 0..pack.catalog.count() {
                    record(row)?;
                }
            }
        }
        count_objects::loose_entries::<H>(dir, |path, id, inode| {
            if let Some(id) = id
                && (dir != root
                    || !possible.get(&id).is_some_and(|stamp| {
                        // The candidate pass checks the full stamp, marking an
                        // in-place change before it can reach the removal plan.
                        if defer_stamp && inode != 0 { inode == stamp.inode } else { stamp.matches(path) }
                    }))
            {
                pending.record(Source::Kept, id);
            }
            Ok(false)
        })?;
    }
    Ok(true)
}

mod liveness {
    use super::{Bodies, Boundaries, HashKind, HashSet, Id, ObjectStore, ReadPack, Result, expand};

    // There is no constructor from a bitmap, commit graph or placement walk.
    pub(super) struct Walked<H: HashKind>(HashSet<Id<H>>);

    impl<H: HashKind> Walked<H> {
        pub(super) fn from_roots(
            store: &ObjectStore<H>,
            roots: Vec<Id<H>>,
            bounds: &Boundaries<H>,
            pack: Option<&ReadPack<H>>,
        ) -> Result<Self> {
            // A reused pack was proved closed by the previous strict walk.
            let (mut live, mode) = match pack {
                Some(pack) => (Self(pack.ids().iter().copied().collect()), Bodies::Verified),
                None => (Self(HashSet::new()), Bodies::VerifiedPack),
            };
            expand(store, roots, &mut live.0, mode, Some(bounds), None)?;
            Ok(live)
        }

        pub(super) fn mark(
            &mut self,
            store: &ObjectStore<H>,
            roots: Vec<Id<H>>,
            bounds: Option<&Boundaries<H>>,
        ) -> Result<()> {
            expand(store, roots, &mut self.0, Bodies::Verified, bounds, None)?;
            Ok(())
        }

        pub(super) fn contains(&self, id: &Id<H>) -> bool {
            self.0.contains(id)
        }
    }

    pub(super) enum Marks<H: HashKind> {
        Listing(HashSet<Id<H>>),
        Walked(Walked<H>),
    }

    impl<H: HashKind> Marks<H> {
        pub(super) fn mark(&mut self, store: &ObjectStore<H>, roots: Vec<Id<H>>, bounds: &Boundaries<H>) -> Result<()> {
            match self {
                Self::Listing(seen) => expand(store, roots, seen, Bodies::Headers, Some(bounds), None).map(|_| ()),
                Self::Walked(live) => live.mark(store, roots, Some(bounds)),
            }
        }

        pub(super) fn contains(&self, id: &Id<H>) -> bool {
            match self {
                Self::Listing(seen) => seen.contains(id),
                Self::Walked(live) => live.contains(id),
            }
        }
    }
}
use liveness::{Marks, Walked};

fn execute<H: HashKind>(ctx: &mut Context<'_>, opts: Options<'_>, horizon: Option<Horizon<H>>) -> Result<ExitStatus> {
    let mut store = ctx.objects::<H>()?;
    let root = store.dirs().next().ok_or_else(|| Error::invalid("missing object directory"))?;
    // For ordinary aged prune, an empty candidate inventory leaves only the
    // separately verified prune-packed operation. No root decision is used there.
    let aged_only = !opts.dry
        && !opts.verbose
        && (1..u64::MAX).contains(&opts.expiry)
        && opts.tips.is_empty()
        && ctx.repo.config.raw("gc.recentobjectshook").is_none();
    if !aged_only {
        crate::refs::verify_stores::<H>(ctx, false)?;
    }
    let defer_roots = aged_only || opts.dry && opts.expiry != 0 && opts.tips.is_empty();
    let mut pending = if defer_roots { Roots::empty() } else { plan_roots(ctx, &store, false, &[], None)? };
    let shallow = ctx.repo.layout.common_dir.join("shallow");
    let prior = Stamp::get(&shallow)?;
    if horizon.as_ref().is_some_and(|h| h.shallow != prior) {
        return Err(Error::invalid("shallow boundary changed"));
    }
    let partial = check_promisor::<H>(ctx)?;
    let mut boundaries = Boundaries::<H>::default();
    if prior.is_some() {
        boundaries.shallow.extend(crate::transfer::shallow::read::<H>(&shallow)?);
    }
    for tip in opts.tips {
        let id = revision::resolve::<H>(ctx, tip)
            .map_err(|err| {
                if revision::is_missing(&err) {
                    Error::invalid(format!("unrecognized argument: {}", String::from_utf8_lossy(tip)))
                } else {
                    err
                }
            })?
            .id;
        // Full object names can resolve without an object, even on the no-expiry path.
        if !store.contains(&id)? {
            return Err(Error::invalid(format!("unable to parse object: {}", String::from_utf8_lossy(tip))));
        }
        pending.record(Source::Reference, id);
    }
    if opts.expiry == 0 {
        return prune_packed::duplicates::<H>(ctx, opts.dry);
    }
    if !opts.dry && !aged_only {
        index_generations(ctx)?;
    }
    let mut loose = 0;
    let mut possible = HashMap::new();
    let mut ordered = Vec::new();
    let mut available = Availability::default();
    let mut reader = store.reader();
    let mut kept = Vec::new();
    count_objects::loose_files::<H>(root, |path, id| {
        let Some(id) = id else {
            if path.extension().is_some_and(|extension| extension == "keep")
                && let Some((parent, name)) = path.parent().and_then(Path::file_name).zip(path.file_stem())
                && let Some(id) = Id::<H>::from_hex(&[parent.as_bytes(), name.as_bytes()].concat())
            {
                kept.push(id);
            }
            // GC has restored these before its repack.
            if !opts.dry
                && horizon.is_none()
                && let Some(id) = prune_packed::restore(&mut reader, path)?
            {
                pending.record(Source::Kept, id);
            }
            return Ok(());
        };
        let Some(stamp) = Stamp::get(path)? else { return Ok(()) };
        loose += 1;
        if stamp.older_than_or_equal(opts.expiry)
            && horizon.as_ref().is_none_or(|h| h.files.get(&id) == Some(&stamp))
            && available.inventory(path)
            && path.file_name().is_some_and(|n| !n.as_bytes().iter().any(u8::is_ascii_uppercase))
        {
            if possible.insert(id, stamp).is_none() {
                ordered.push(id);
            }
        } else {
            pending.record(Source::Kept, id);
        }
        Ok(())
    })?;
    for id in kept {
        if possible.remove(&id).is_some() {
            pending.record(Source::Kept, id);
        }
    }
    if aged_only {
        if possible.is_empty() {
            return prune_packed::duplicates::<H>(ctx, false);
        }
        crate::refs::verify_stores::<H>(ctx, false)?;
        index_generations(ctx)?;
    }
    if defer_roots && (loose != 0 || prior.is_some() || partial) {
        let mut normal = plan_roots(ctx, &store, false, &[], None)?;
        normal.ordinary.append(&mut pending.ordinary);
        normal.operations.append(&mut pending.operations);
        pending = normal;
    }
    // Bound the removal plan before calling out. storage_roots treats later
    // arrivals and replacements as roots, including their older dependencies.
    if let Some(limit) = &horizon {
        for &id in &limit.recent {
            pending.record(Source::Recent, id);
        }
    } else if loose != 0
        && ctx.repo.config.raw("gc.recentobjectshook").is_some()
        && (!possible.is_empty() || !prune_packed::catalogs::<H>(&root.join("pack"))?.is_empty())
    {
        for id in recent(ctx, &store)? {
            pending.record(Source::Recent, id);
        }
        let fresh = ctx.objects::<H>()?;
        if !fresh.dirs().eq(store.dirs()) || check_promisor::<H>(ctx)? != partial {
            return Err(Error::invalid("object storage changed during recent objects hook"));
        }
        store = fresh;
    }
    if possible.is_empty() {
        return prune_packed::duplicates::<H>(ctx, opts.dry);
    }
    // A peer installs or retires a pack one name at a time.
    at("scanned");
    let mut indexed = storage_roots(&store, &possible, partial, !opts.dry, &mut boundaries, &mut pending)?;
    let patience = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while !indexed && horizon.is_none() && std::time::Instant::now() < patience {
        std::thread::sleep(std::time::Duration::from_millis(5));
        store = ctx.objects::<H>()?;
        indexed = storage_roots(&store, &possible, partial, !opts.dry, &mut boundaries, &mut pending)?;
    }
    let root = store.dirs().next().ok_or_else(|| Error::invalid("missing object directory"))?;
    if !indexed {
        // Repack already published replacements and pruned verified duplicates.
        // Keep every loose copy if an unindexed pack could depend on it.
        if horizon.is_some() {
            return Ok(ExitStatus::Success);
        }
        return Err(Error::invalid("unindexed pack during prune"));
    }
    // prune -n only lists, so a bitmap may answer for it, as in Git. It never
    // selects what is deleted: then every link is read.
    let pending = pending.into_all();
    let listed = if opts.dry && prior.is_none() && !partial {
        let mut history = crate::ranges::history(ctx, &store)?;
        crate::pack_objects::bitmap_closure(ctx, &store, &mut history, &pending, &[], None).ok().flatten()
    } else {
        None
    };
    let reused = horizon.as_ref().and_then(|h| h.pack.as_ref()).filter(|pack| pack.current());
    let mut live = match listed {
        Some(ids) => Marks::Listing(ids.into_iter().collect()),
        None if opts.dry => {
            let mut seen = HashSet::new();
            expand(&store, pending, &mut seen, Bodies::Headers, Some(&boundaries), None)?;
            Marks::Listing(seen)
        }
        None => Marks::Walked(Walked::from_roots(&store, pending, &boundaries, reused)?),
    };
    let mut path = PathBuf::new();
    let mut victims = Vec::new();
    let mut links = HashMap::new();
    let mut body = Vec::new();
    let mut reader = store.reader();
    let hooked = ctx.repo.config.raw("gc.recentobjectshook").is_some();
    for id in ordered {
        if live.contains(&id) {
            continue;
        }
        let Some(&stamp) = possible.get(&id) else { continue };
        loose_path(root, id, &mut path)?;
        // Only the hook runs a program that can keep an object after it was listed.
        if hooked && !available.unkept(&path) {
            live.mark(&store, vec![id], &boundaries)?;
            continue;
        }
        // As in Git, listing reads only the type; removal checks the whole copy.
        body.clear();
        let kind = if opts.dry {
            Some(reader.header(&id)?.0)
        } else {
            match prune_packed::inspect_candidate(&mut reader, &path, &id, Some(&mut body)) {
                // A peer removed or replaced it since it was listed.
                Err(_) if !stamp.matches(&path) => None,
                result => result?,
            }
        };
        if let Some(kind) = kind {
            if !opts.dry && kind != ObjectKind::Blob {
                let mut children = Vec::new();
                fsck::links(kind, &body, false, |child, _| {
                    if possible.contains_key(&child) {
                        children.push(child);
                    }
                })?;
                if !children.is_empty() {
                    links.insert(id, children);
                }
            }
            victims.push((id, stamp, kind));
        } else {
            live.mark(&store, vec![id], &boundaries)?;
        }
    }
    // Catch references, reflogs and staged entries that appeared during the
    // physical scan before making the first change.
    if horizon.is_some() && prior.is_none() { check_layout(ctx, true) } else { standalone_layout(ctx) }
        .map_err(|_| Error::invalid("reachability changed during prune"))?;
    let guard = if prior.is_some() && !opts.dry { Some(Lock::take(&shallow, FileMode::Normal)?) } else { None };
    if Stamp::get(&shallow)? != prior {
        return Err(Error::invalid("shallow boundary changed"));
    }
    live.mark(&store, roots(ctx, &store)?, &boundaries)?;
    victims.retain(|(id, _, _)| !live.contains(id));
    let removal = match &mut live {
        Marks::Walked(live) if !opts.dry => Some((removal_order(&victims, &links)?, live)),
        _ => None,
    };
    // Keep Git's enumeration order for reporting, independent of unlink order.
    for &(id, stamp, kind) in &victims {
        loose_path(root, id, &mut path)?;
        if (opts.dry || opts.verbose) && (available.current(&path).is_none() || !stamp.matches(&path)) {
            return Err(Error::invalid("prune candidate changed"));
        }
        if opts.verbose || opts.dry {
            ctx.line(format!("{id} {}", kind.name()).as_bytes())?;
        }
    }
    let Some((order, live)) = removal else {
        return prune_packed::duplicates::<H>(ctx, true);
    };
    if opts.verbose && !order.is_empty() {
        // The output sink can block indefinitely. Recheck the entire reported
        // plan before unlinking anything, without replaying recent-object hooks.
        ctx.out.flush().map_err(crate::output_error)?;
        let changed = || Error::invalid("reachability changed during verbose prune");
        standalone_layout(ctx).map_err(|_| changed())?;
        let fresh = ctx.objects::<H>()?;
        let mut pending = Roots::empty();
        if !fresh.dirs().eq(store.dirs())
            || !storage_roots(&fresh, &possible, partial, false, &mut boundaries, &mut pending)?
        {
            return Err(changed());
        }
        pending.ordinary.extend(roots(ctx, &fresh)?);
        live.mark(&fresh, pending.into_all(), Some(&boundaries))?;
        if Stamp::get(&shallow)? != prior {
            return Err(Error::invalid("shallow boundary changed"));
        }
        for &(id, stamp, _) in &victims {
            loose_path(root, id, &mut path)?;
            if live.contains(&id) || available.current(&path).is_none() || !stamp.matches(&path) {
                return Err(changed());
            }
        }
    }
    // Repack materializes expired packed objects as loose copies. Archive
    // only the final victims, after marking all newly visible roots.
    let archive = if let Some(dir) = horizon.as_ref().and_then(|h| h.archive.as_deref())
        && !order.is_empty()
    {
        let published = crate::repack::archive(ctx, &store, dir, &victims)?;
        // A new root may have appeared during the external pack write.
        check_layout(ctx, true).map_err(|_| Error::invalid("reachability changed during archive"))?;
        live.mark(&store, roots(ctx, &store)?, None)?;
        if victims.iter().any(|(id, _, _)| live.contains(id)) {
            return Err(Error::invalid("archive candidate became reachable"));
        }
        Some(published)
    } else {
        None
    };
    if !order.is_empty() {
        at("planned");
        settle(ctx, live, &victims, &boundaries)?;
        at("settled");
    }
    // Removal of one copy is authorized by these and by the look after its move.
    let guard_plan = || -> Result<()> {
        if let Some((_, pack, ages)) = &archive
            && (!pack.verified_unchanged() || !ages.matches(&pack.path.with_extension("mtimes")))
        {
            return Err(Error::invalid("gc archive changed during expiration"));
        }
        if prior.is_some() && Stamp::get(&shallow)? != prior {
            return Err(Error::invalid("shallow boundary changed"));
        }
        if reused.is_some_and(|pack| !pack.current()) {
            return Err(Error::invalid("verified pack changed during expiration"));
        }
        Ok(())
    };
    let mut removed = 0;
    // Each level holds only objects whose users are in earlier ones.
    for level in order {
        let mut batch = Vec::with_capacity(level.len());
        for slot in level {
            let &(id, stamp, _) = victims.get(slot).ok_or_else(bad_plan)?;
            if !live.contains(&id) {
                batch.push((id, stamp));
            }
        }
        // Neighbours share a fan-out directory, which is then opened once.
        batch.sort_unstable_by_key(|&(id, _)| id);
        let mut left = Vec::new();
        prune_packed::retire_loose(root, &batch, guard_plan, &mut left)?;
        removed += batch.len() - left.len();
        // Keep a rewritten object with all it names. A peer may have removed it.
        for id in left {
            loose_path(root, id, &mut path)?;
            if Stamp::get(&path)?.is_some() {
                live.mark(&store, vec![id], Some(&boundaries))?;
            }
        }
    }
    let removed_all = removed == loose;
    // Only retire boundaries actually unlinked here and still absent under lock.
    if let Some(mut lock) = guard {
        let fresh = ctx.objects::<H>()?;
        let mut remaining = boundaries.shallow;
        let original = remaining.len();
        for (id, _, _) in &victims {
            if remaining.contains(id) && !fresh.contains(id)? {
                remaining.remove(id);
            }
        }
        if remaining.len() != original && Stamp::get(&shallow)? == prior {
            if remaining.is_empty() {
                fs::remove_file(&shallow).map_err(|e| Error::io("prune shallow", &shallow, e))?;
            } else if horizon.is_some() {
                for id in remaining {
                    writeln!(lock, "{id}").map_err(|e| Error::io("write shallow file", lock.path(), e))?;
                }
                lock.commit()?;
            }
        }
    }
    // New arrivals were not part of this sweep and need not be checked for duplicates.
    if removed_all { Ok(ExitStatus::Success) } else { prune_packed::duplicates::<H>(ctx, opts.dry) }
}

/// Read the roots again until they agree on the victims. Marks only grow and
/// nothing is added to the plan. A pending index or ref draft can name an old
/// object without writing it, so each one seen must be published or dropped
/// before the roots are read.
fn settle<H: HashKind>(
    ctx: &Context<'_>,
    live: &mut Walked<H>,
    victims: &[(Id<H>, Stamp, ObjectKind)],
    bounds: &Boundaries<H>,
) -> Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let count = |live: &Walked<H>| victims.iter().filter(|victim| !live.contains(&victim.0)).count();
    for _ in 0..5 {
        wait_drafts(ctx, deadline)?;
        let mut seen = published_indexes(ctx)?;
        let before = count(live);
        let store = ctx.objects::<H>()?;
        live.mark(&store, roots(ctx, &store)?, Some(bounds))?;
        at("read");
        // Writers replace an index faster than all roots can be read, so
        // follow only the indexes replaced since. Some are replaced without
        // pause: what is published after the last round is a later change.
        let mut gone = false;
        for _ in 0..3 {
            let now = published_indexes(ctx)?;
            if now == seen {
                break;
            }
            let store = ctx.objects::<H>()?;
            let mut added = Vec::new();
            for (path, stamp) in &now {
                if let Some(dir) = path.parent()
                    && stamp.is_some()
                    && !seen.iter().any(|(old, known)| old == path && known == stamp)
                {
                    let layout = &ctx.repo.layout;
                    // A checkout or a new worktree can also have moved HEAD to an old commit.
                    let head = || -> Result<Option<Id<H>>> {
                        if *path == layout.index_file && dir != layout.git_dir {
                            return Ok(None);
                        }
                        let refs = fsck::worktree_refs::<H>(layout, dir);
                        Ok(refs.resolve(fori_refs::RefName::new(b"HEAD")?)?.id)
                    };
                    let index = fsck::index_roots(&store, dir, path, |id, _, _| {
                        added.push(id);
                        Ok(())
                    });
                    match index.and_then(|()| head()) {
                        // Its worktree is being removed: list them all again.
                        Err(e) if e.is_not_found() => gone = true,
                        other => added.extend(other?),
                    }
                }
            }
            live.mark(&store, added, Some(bounds))?;
            seen = now;
        }
        if count(live) == before && !gone {
            return Ok(());
        }
    }
    Err(Error::invalid("reachability kept changing during prune"))
}

/// Wait for the writers that hold a reservation now, not for later ones.
fn wait_drafts(ctx: &Context<'_>, deadline: std::time::Instant) -> Result<()> {
    use std::{
        os::unix::fs::MetadataExt,
        time::{Duration, Instant},
    };
    let held = |path: &Path| path.symlink_metadata().ok().map(|m| (m.dev(), m.ino()));
    let mut drafts: Vec<_> = ref_drafts(ctx)?.into_iter().map(|path| (held(&path), path, false)).collect();
    for mut path in index_paths(ctx)? {
        path.as_mut_os_string().push(".lock");
        drafts.push((held(&path), path, true));
    }
    let end = deadline.min(Instant::now() + Duration::from_secs(1));
    loop {
        drafts.retain(|(id, path, _)| id.is_some() && held(path) == *id);
        let Some((_, path, index)) = drafts.first() else { return Ok(()) };
        if Instant::now() >= end {
            return Err(if *index {
                Error::invalid(format!("cannot prune while an index is locked: '{}'", path.display()))
            } else {
                Error::invalid("cannot prune during a reference transaction")
            });
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// What a test's peer does at a named point of this thread's prune.
#[cfg(test)]
type Peer = (&'static str, Box<dyn FnOnce()>);
#[cfg(test)]
thread_local! {
    pub(super) static PEERS: std::cell::RefCell<Vec<Peer>> = const { std::cell::RefCell::new(Vec::new()) };
}
pub(crate) fn at(_point: &str) {
    #[cfg(test)]
    {
        let peer =
            PEERS.with_borrow_mut(|peers| peers.iter().position(|peer| peer.0 == _point).map(|i| peers.remove(i)));
        if let Some((_, peer)) = peer {
            peer();
        }
    }
}

fn bad_plan() -> Error {
    Error::corrupt("inconsistent prune dependency graph")
}

// Remove users before dependencies. A kill or a newly marked file then
// leaves a closed set even for the unreachable part of the repository.
fn removal_order<H: HashKind>(
    victims: &[(Id<H>, Stamp, ObjectKind)],
    links: &HashMap<Id<H>, Vec<Id<H>>>,
) -> Result<Vec<Vec<usize>>> {
    if links.is_empty() {
        return Ok(vec![(0..victims.len()).collect()]);
    }
    let slots: HashMap<_, _> = victims.iter().enumerate().map(|(i, v)| (v.0, i)).collect();
    let mut users = vec![0usize; victims.len()];
    let mut edges = Vec::new();
    let mut ranges = Vec::with_capacity(victims.len());
    for &(id, _, _) in victims {
        let start = edges.len();
        if let Some(children) = links.get(&id) {
            edges.extend(children.iter().filter_map(|child| slots.get(child).copied()));
        }
        ranges.push(start..edges.len());
    }
    for &slot in &edges {
        let n = users.get_mut(slot).ok_or_else(bad_plan)?;
        *n = n.checked_add(1).ok_or_else(bad_plan)?;
    }
    let mut level: Vec<_> = users.iter().enumerate().filter_map(|(i, &n)| (n == 0).then_some(i)).collect();
    let mut levels = Vec::new();
    let mut placed = 0;
    while !level.is_empty() {
        let mut next = Vec::new();
        for &slot in &level {
            let range = ranges.get(slot).ok_or_else(bad_plan)?;
            for &child in edges.get(range.clone()).ok_or_else(bad_plan)? {
                let n = users.get_mut(child).ok_or_else(bad_plan)?;
                *n = n.checked_sub(1).ok_or_else(bad_plan)?;
                if *n == 0 {
                    next.push(child);
                }
            }
        }
        placed += level.len();
        levels.push(std::mem::replace(&mut level, next));
    }
    if placed != victims.len() {
        return Err(bad_plan());
    }
    Ok(levels)
}

pub(super) fn loose_path<H: HashKind>(root: &Path, id: Id<H>, out: &mut PathBuf) -> Result<()> {
    let hex = id.hex();
    let (prefix, file) = hex.as_str().split_at_checked(2).ok_or_else(|| Error::invalid("object name"))?;
    out.clear();
    out.push(root);
    out.push(prefix);
    out.push(file);
    Ok(())
}
