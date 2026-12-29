//! Topologically order the unshown parents. A boundary can itself be the
//! parent of another boundary and needs a lane until all its children print.
use fori_core::{HashKind, Id, Result};
use fori_history::Commit;
use fori_odb::ObjectStore;
use std::collections::{HashMap, HashSet};

pub(super) fn sort<H: HashKind>(
    store: &ObjectStore<H>,
    edges: &mut Vec<Id<H>>,
    shown: &HashSet<Id<H>>,
    first: bool,
) -> Result<HashSet<Id<H>>> {
    let mut pending = HashSet::new();
    edges.retain(|id| !shown.contains(id) && pending.insert(*id));
    let mut parents = HashMap::new();
    let mut children = HashMap::<_, usize>::new();
    let mut raw = Vec::new();
    for &id in edges.iter() {
        store.read(&id, &mut raw)?;
        for p in
            Commit::<H>::parse(&raw)?.parents().take(if first { 1 } else { usize::MAX }).filter(|p| pending.contains(p))
        {
            parents.entry(id).or_insert_with(Vec::new).push(p);
            *children.entry(p).or_default() += 1;
        }
    }
    let mut ready = edges.iter().copied().filter(|id| !children.contains_key(id)).collect::<Vec<_>>();
    edges.clear();
    while let Some(id) = ready.pop() {
        edges.push(id);
        for parent in parents.get(&id).into_iter().flatten() {
            if let Some(count) = children.get_mut(parent) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    ready.push(*parent);
                }
            }
        }
    }
    edges.reverse();
    Ok(pending)
}
