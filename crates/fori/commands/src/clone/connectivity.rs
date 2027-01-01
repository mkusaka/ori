//! Local copies have no incoming pack verification. Where the source moved or
//! is borrowed from, check every reachable object before publishing refs.
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::{History, Peel, peel_with, walk_trees};
use fori_odb::ObjectStore;
use std::collections::HashSet;

pub(super) fn check<H: HashKind>(store: &ObjectStore<H>, tips: &[Id<H>]) -> Result<()> {
    let mut history = History::new(store, Default::default());
    let mut pending = Vec::new();
    let mut trees = HashSet::new();
    let mut ids = Vec::new();
    let mut bytes = Vec::new();
    for &tip in tips {
        let (id, kind) = peel_with(store, tip, Peel::Tags, &mut bytes, |id| ids.push(id))?;
        match kind {
            ObjectKind::Commit => pending.push(history.position(id)?),
            ObjectKind::Tree => {
                trees.insert(id);
            }
            ObjectKind::Blob => (),
            ObjectKind::Tag => return Err(Error::corrupt("unpeeled clone tip")),
        }
    }
    let mut visited = HashSet::new();
    while let Some(pos) = pending.pop() {
        let id = history.id(pos)?;
        if visited.insert(id) {
            ids.push(id);
            let commit = history.get(pos)?;
            trees.insert(commit.tree);
            pending.extend(commit.parents.iter().copied());
        }
    }
    let frontier: Vec<_> = trees.iter().copied().collect();
    ids.extend_from_slice(&frontier);
    walk_trees(store, frontier, usize::MAX, false, |id, kind| {
        let new = if kind == ObjectKind::Tree { trees.insert(id) } else { visited.insert(id) };
        if new {
            ids.push(id);
        }
        Ok(new)
    })?;
    let mut present = Vec::new();
    store.probe(&ids, &mut present)?;
    if present.contains(&false) {
        return Err(Error::corrupt("incomplete local clone"));
    }
    Ok(())
}
