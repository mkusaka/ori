//! Topologically order the unshown parents. A boundary can itself be the
//! parent of another boundary and needs a lane until all its children print.
use fori_core::{HashKind, Id, Result};
use fori_history::{Commit, Order};
use fori_odb::ObjectStore;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

pub(crate) fn sort<H: HashKind>(
    store: &ObjectStore<H>,
    edges: &mut Vec<Id<H>>,
    shown: &HashSet<Id<H>>,
    first: bool,
) -> Result<HashSet<Id<H>>> {
    let mut raw = Vec::new();
    sort_with(edges, shown, Order::Default, |id, out| {
        store.read(&id, &mut raw)?;
        out.extend(Commit::<H>::parse(&raw)?.parents().take(if first { 1 } else { usize::MAX }));
        Ok(0)
    })
}

pub(crate) fn sort_with<H: HashKind>(
    edges: &mut Vec<Id<H>>,
    shown: &HashSet<Id<H>>,
    order: Order,
    mut load: impl FnMut(Id<H>, &mut Vec<Id<H>>) -> Result<u64>,
) -> Result<HashSet<Id<H>>> {
    let mut pending = HashSet::new();
    edges.retain(|id| !shown.contains(id) && pending.insert(*id));
    let mut parents = HashMap::new();
    let mut children = HashMap::<_, usize>::new();
    let dated = matches!(order, Order::Date | Order::AuthorDate);
    let mut times = HashMap::new();
    let mut related = Vec::new();
    for &id in edges.iter().rev() {
        related.clear();
        let time = load(id, &mut related)?;
        if dated {
            times.insert(id, time);
        }
        for p in related.iter().copied().filter(|p| pending.contains(p)) {
            parents.entry(id).or_insert_with(Vec::new).push(p);
            *children.entry(p).or_default() += 1;
        }
    }
    let mut ready = edges.iter().copied().filter(|id| !children.contains_key(id)).collect::<Vec<_>>();
    let mut queue = BinaryHeap::new();
    let mut ordinal = 0usize;
    let mut enqueue = |queue: &mut BinaryHeap<_>, id| {
        queue.push((times.get(&id).copied().unwrap_or_default(), Reverse(ordinal), id));
        ordinal += 1;
    };
    if dated {
        for id in ready.drain(..).rev() {
            enqueue(&mut queue, id);
        }
    }
    edges.clear();
    while let Some(id) = ready.pop().or_else(|| queue.pop().map(|(_, _, id)| id)) {
        edges.push(id);
        for parent in parents.get(&id).into_iter().flatten() {
            if let Some(count) = children.get_mut(parent) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    if dated {
                        enqueue(&mut queue, *parent);
                    } else {
                        ready.push(*parent);
                    }
                }
            }
        }
    }
    // Return a stack: the next boundary to emit is last.
    edges.reverse();
    Ok(pending)
}
