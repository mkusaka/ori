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
    if !negotiated
        && !by_path
        && let ([tip], [base]) = (tips, bases)
        && store.header(tip)?.0 == ObjectKind::Commit
        && store.header(base)?.0 == ObjectKind::Commit
        && let Some(plan) = linear(store, history, *tip, *base)?
    {
        return Ok(plan);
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

// Each commit needs its own snapshot, not just the final diff. Compare to
// the advertised tree, so only objects the peer already has can be omitted
// or used as external delta bases. Merges and unrelated histories use the
// general closure walker. Bound the speculative walk on a forced update.
fn linear<H: HashKind>(
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    tip: Id<H>,
    base: Id<H>,
) -> Result<Option<Objects<H>>> {
    let mut pos = history.position(tip)?;
    let stop = history.position(base)?;
    let boundary = history.get(stop)?.tree;
    let mut plan = Objects::default();
    let mut trees = Vec::new();
    while pos != stop {
        if plan.ids.len() == 1024 {
            return Ok(None);
        }
        plan.ids.push(history.id(pos)?);
        let commit = history.get(pos)?;
        let [parent] = commit.parents else {
            return Ok(None);
        };
        trees.push((commit.tree, Some(boundary)));
        pos = *parent;
    }
    let mut reader = store.reader();
    let mut seen = HashSet::new();
    let mut have = HashSet::from([boundary]);
    let mut added = Vec::new();
    let mut revisit = false;
    let (mut old, mut new) = (Vec::new(), Vec::new());
    let mut cached = None;
    // Finish paired directories first. A subtree under a new name may be
    // present in a different changed directory, even in a partial clone.
    while let Some((id, prior)) = trees.pop().or_else(|| if revisit { None } else { added.pop() }) {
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
            if right.item.mode == DIRECTORY {
                let pending = if other.is_some() { &mut trees } else { &mut added };
                pending.push((right.item.id, other));
            } else if seen.insert(right.item.id) {
                plan.ids.push(right.item.id);
                plan.bases.extend(other);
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
