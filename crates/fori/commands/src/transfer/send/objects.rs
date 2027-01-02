//! Limit push object selection to the change in the common fast-forward case.
use crate::pack_objects::{Hints, closure_with_hints};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::{DIRECTORY, TreeIter, base_name_compare};
use fori_history::History;
use fori_odb::ObjectStore;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(crate) struct Objects<H: HashKind> {
    pub names: HashMap<Id<H>, u32>,
    pub ids: Vec<Id<H>>,
    pub bases: Vec<Id<H>>,
}

#[derive(Clone, Copy)]
pub(crate) enum Walk {
    Plain,
    ByPath,
    Bitmap { use_midx: bool },
}

pub(crate) fn objects<H: HashKind>(
    store: &ObjectStore<H>,
    shallow: &[Id<H>],
    tips: &[Id<H>],
    bases: &[Id<H>],
    remote_shallow: &[Id<H>],
    negotiated: bool,
    walk: Walk,
) -> Result<Objects<H>> {
    let by_path = matches!(walk, Walk::ByPath);
    if tips.is_empty() {
        return Ok(Objects::default());
    }
    // Refspecs resolve through replacements, but a pack must contain the
    // parents and trees named by the actual commits, up to the announced roots.
    let mut overrides = fori_history::Overrides::default();
    for &id in shallow {
        overrides.shallow(id);
    }
    let history = &mut History::new(store, overrides);
    // Negotiation excludes the whole common closure, not just objects
    // visible in the changed directories of the boundary snapshot.
    let complete = shallow.is_empty() && remote_shallow.is_empty();
    if !negotiated
        && !by_path
        && !bases.is_empty()
        && (complete || bases.len() == 1)
        && let [tip] = tips
        && store.header(tip)?.0 == ObjectKind::Commit
    {
        match fast_forward(store, history, *tip, bases, complete) {
            Ok(Some(plan)) => return Ok(plan),
            Ok(None) => (),
            // The full walk may prove that a missing local object is already remote.
            Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => (),
            Err(e) => return Err(e),
        }
    }
    let mut seen = HashSet::new();
    // A receive-pack .have may name a locally present commit whose tree
    // or parents we never fetched. Its closure is only an optimization:
    // discard the partial exclusion set and require the full positive walk.
    // A receiver's shallow roots cut only the negative walk. A new tip
    // can still reach older history by a different path.
    let mut remote;
    let exclusions = if remote_shallow.is_empty() {
        &mut *history
    } else {
        let mut overrides = fori_history::Overrides::default();
        for &id in remote_shallow {
            overrides.shallow(id);
        }
        remote = History::new(store, overrides);
        &mut remote
    };
    let _walk = by_path.then(|| fori_core::trace::region("pack-objects", "path-walk"));
    let mut hints = by_path.then(Hints::by_path);
    // A bitmap can replace the peer's full HAVE walk, never a shallow boundary
    // or a path-hint walk. A missing or unreadable index is only a cache miss.
    let mut bases = if let Walk::Bitmap { use_midx } = walk
        && shallow.is_empty()
        && remote_shallow.is_empty()
        && let [base] = bases
        && let Ok(Some(index)) = fori_history::Bitmap::open(store, Some(*base), use_midx, true, false)
        && index.indexed()
    {
        let ids = index.reachable(true)?;
        seen.extend(ids.iter().copied());
        fori_core::trace::number("bitmap", "bitmap/hits", 1);
        ids
    } else {
        match closure_with_hints(store, exclusions, bases, &mut seen, hints.as_mut()) {
            Ok(bases) => bases,
            Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => {
                seen.clear();
                Vec::new()
            }
            Err(e) => return Err(e),
        }
    };
    let ids = closure_with_hints(store, history, tips, &mut seen, hints.as_mut())?;
    let names = if let Some(hints) = hints {
        // Only offer external delta bases for paths present in the outgoing pack.
        let paths: HashSet<_> = ids.iter().filter_map(|id| hints.names.get(id)).collect();
        bases.retain(|id| hints.names.get(id).is_some_and(|path| paths.contains(path)));
        hints.names
    } else {
        HashMap::new()
    };
    Ok(Objects { ids, bases, names })
}

// Compare every outgoing snapshot against an advertised base, not just the
// final diff. Merges need the base's commit ancestry, but not its older trees.
fn fast_forward<H: HashKind>(
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    tip: Id<H>,
    bases: &[Id<H>],
    complete: bool,
) -> Result<Option<Objects<H>>> {
    let start = history.position(tip)?;
    let mut pos = start;
    let mut snapshots = Vec::new();
    let mut merge = false;
    let base = loop {
        let id = history.id(pos)?;
        if bases.binary_search(&id).is_ok() {
            if store.header(&id)?.0 != ObjectKind::Commit {
                return Ok(None);
            }
            break id;
        }
        if snapshots.len() == 2048 {
            return Ok(None);
        }
        let row = history.get(pos)?;
        if row.parents.len() > 1 {
            if !complete {
                return Ok(None);
            }
            merge = true;
        }
        let Some(&parent) = row.parents.first() else { return Ok(None) };
        snapshots.push((id, row.tree));
        pos = parent;
    };
    let boundary = history.get(pos)?.tree;
    let mut reader = store.reader();
    let mut have = HashSet::from([boundary]);
    if merge {
        let (commits, edges) = history.transfer_range(&[tip], &[base])?;
        if commits.len() > 8192 {
            return Ok(None);
        }
        snapshots.clear();
        for pos in commits {
            snapshots.push((history.id(pos)?, history.get(pos)?.tree));
        }
        // Every excluded parent has a peer-owned snapshot, even when a merge
        // entered the advertised history well behind the first-parent base.
        let mut excluded = HashSet::new();
        crate::transfer::connect::mark_trees(
            &mut reader,
            edges.into_iter().filter_map(|edge| edge.tree).collect(),
            &mut excluded,
        )?;
        have.extend(excluded.into_iter().map(|(id, _)| id));
    }
    let (ids, mut trees): (_, Vec<_>) = snapshots.into_iter().map(|(id, tree)| (id, (tree, Some(boundary), 0))).unzip();
    let mut plan = Objects { ids, ..Default::default() };
    let mut seen = HashSet::new();
    let mut added = Vec::new();
    let mut revisit = false;
    let (mut old, mut new) = (Vec::new(), Vec::new());
    let mut cached = None;
    // Finish paired directories first. A subtree under a new name may be
    // present in a different changed directory, even in a partial clone.
    while let Some((id, prior, prefix)) = trees.pop().or_else(|| if revisit { None } else { added.pop() }) {
        if have.contains(&id) || !seen.insert(id) {
            continue;
        }
        if let Some(other) = prior
            && prior != cached
        {
            cached = None;
            match reader.read(&other, &mut old) {
                Ok(ObjectKind::Tree) => {
                    cached = prior;
                    plan.bases.push(other);
                    if prefix != 0 {
                        plan.names.entry(other).or_insert(prefix);
                    }
                    // Mark the whole level, including removed and trailing entries.
                    // A gitlink names a commit in another repository, not a HAVE.
                    for entry in TreeIter::<H>::new(&old) {
                        let item = entry?.item;
                        if item.mode == 0o160000 {
                            continue;
                        }
                        have.insert(item.id);
                        if item.mode == DIRECTORY && seen.contains(&item.id) {
                            revisit = true;
                        }
                    }
                }
                Ok(_) => return Err(Error::corrupt("expected tree")),
                // Without the old tree, send this entire new directory instead.
                Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => (),
                Err(e) => return Err(e),
            }
        }
        plan.ids.push(id);
        if prefix != 0 {
            plan.names.entry(id).or_insert(prefix);
        }
        match reader.read(&id, &mut new) {
            Ok(ObjectKind::Tree) => (),
            Ok(_) => return Err(Error::corrupt("expected tree")),
            // A later directory may prove the missing subtree is already remote.
            Err(e) if prior.is_some() && matches!(e.reason(), fori_core::Reason::Missing(_)) => {
                revisit = true;
                continue;
            }
            Err(e) => return Err(e),
        }
        let mut before = TreeIter::<H>::new(if prior.is_some() && prior == cached { &old } else { &[] });
        let mut left = before.next().transpose()?;
        for entry in TreeIter::<H>::new(&new) {
            let right = entry?;
            if right.item.mode == 0o160000 || have.contains(&right.item.id) {
                continue;
            }
            let compare =
                |e: &fori_diff::TreeEntry<'_, H>| base_name_compare(e.name, e.item.mode, right.name, right.item.mode);
            while left.as_ref().is_some_and(|e| compare(e).is_lt()) {
                left = before.next().transpose()?;
            }
            let other = left.filter(|e| compare(e).is_eq() && e.item.mode != 0o160000).map(|e| e.item.id);
            let path = crate::pack_objects::name_hash(prefix, right.name);
            if right.item.mode == DIRECTORY {
                let pending = if other.is_some() { &mut trees } else { &mut added };
                pending.push((right.item.id, other, crate::pack_objects::name_hash(path, b"/")));
            } else if seen.insert(right.item.id) {
                plan.ids.push(right.item.id);
                plan.names.entry(right.item.id).or_insert(path);
                if let Some(other) = other {
                    plan.bases.push(other);
                    plan.names.entry(other).or_insert(path);
                }
            }
        }
    }
    if revisit {
        // A late tree mark can invalidate a whole branch of the walk. Recompute
        // from the tip to retain shared children and require every remaining link.
        have.insert(base);
        plan.ids = closure_with_hints(store, history, &[tip], &mut have, None)?;
    } else {
        plan.ids.retain(|id| !have.contains(id));
    }
    plan.bases.sort_unstable();
    plan.bases.dedup();
    Ok(Some(plan))
}
