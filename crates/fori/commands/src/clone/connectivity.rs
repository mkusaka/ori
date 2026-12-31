//! Local copies have no incoming pack verification. Where the source moved or
//! is borrowed from, check every reachable object before publishing refs,
//! reading each tree frontier in pack order.
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::{History, Peel, peel_with};
use fori_odb::{Batch, Body, ObjectStore};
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
    let mut frontier: Vec<_> = trees.iter().copied().collect();
    let mut next = Vec::new();
    let mut reader = store.reader();
    let mut batch = Batch::new(4 << 20);
    while !frontier.is_empty() {
        ids.extend_from_slice(&frontier);
        for page in frontier.chunks(512) {
            for body in reader.read_into(page, &mut batch) {
                let data = match body? {
                    Body::Bytes(ObjectKind::Tree, data) => data,
                    Body::Stream(id) if reader.read(&id, &mut bytes)? == ObjectKind::Tree => &bytes,
                    _ => return Err(Error::corrupt("expected tree")),
                };
                for entry in fori_diff::TreeIter::<H>::new(data) {
                    let item = entry?.item;
                    match item.mode {
                        fori_diff::DIRECTORY => {
                            if trees.insert(item.id) {
                                next.push(item.id);
                            }
                        }
                        0o160000 => (),
                        _ if visited.insert(item.id) => ids.push(item.id),
                        _ => (),
                    }
                }
            }
        }
        frontier.clear();
        std::mem::swap(&mut frontier, &mut next);
    }
    let mut present = Vec::new();
    store.probe(&ids, &mut present)?;
    if present.contains(&false) {
        return Err(Error::corrupt("incomplete local clone"));
    }
    Ok(())
}
