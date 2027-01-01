//! The tree walk for callers that need the set of objects, not Git's order.
//! Each level is read in batches in pack order. It believes the mode of a
//! tree entry: enough to count what would be shown or to check a copy, never
//! to authorise a deletion or pack retirement, which ask for the stored type.
mod rows;

use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_odb::{Batch, Body, ObjectStore};
use std::hash::{DefaultHasher, Hash, Hasher};

/// Walk the trees of `roots`, which the caller has already visited.
/// Other objects than trees are not read: the caller checks that they exist.
/// In display counts already visited records may be omitted from `visit`.
pub fn walk_trees<H: HashKind>(
    store: &ObjectStore<H>,
    roots: Vec<Id<H>>,
    max_depth: usize,
    display_count: bool,
    mut visit: impl FnMut(Id<H>, ObjectKind) -> Result<bool>,
) -> Result<()> {
    let mut frontier: Vec<_> = roots.into_iter().map(|id| (0, id)).collect();
    let mut next = Vec::new();
    let mut reader = store.reader();
    let mut batch = Batch::new(if display_count { 32 << 20 } else { 4 << 20 });
    let mut bytes = Vec::new();
    let mut ids = Vec::new();
    let mut recent = rows::Recent::default();
    let mut depth = 0usize;
    while !frontier.is_empty() {
        if depth > max_depth {
            return Err(Error::invalid("exceeded maximum allowed tree depth"));
        }
        if display_count {
            // This hint never identifies an entry: even collisions require exact bytes.
            frontier.sort_by_key(|(route, _)| *route);
        }
        for page in frontier.chunks(if display_count { 8192 } else { 512 }) {
            ids.clear();
            ids.extend(page.iter().map(|&(_, id)| id));
            for (&(route, _), body) in page.iter().zip(reader.read_into(&ids, &mut batch)) {
                let data = match body? {
                    Body::Bytes(ObjectKind::Tree, data) => data,
                    Body::Stream(id) if reader.read(&id, &mut bytes)? == ObjectKind::Tree => &bytes,
                    _ => return Err(Error::corrupt("expected tree")),
                };
                let mut entry = |row: fori_diff::TreeEntry<'_, H>| {
                    let item = row.item;
                    match item.mode {
                        0o160000 => (),
                        fori_diff::DIRECTORY => {
                            if visit(item.id, ObjectKind::Tree)? {
                                let mut child = 0;
                                if display_count {
                                    let mut hash = DefaultHasher::new();
                                    (route, row.name).hash(&mut hash);
                                    child = hash.finish();
                                }
                                next.push((child, item.id));
                            }
                        }
                        _ => {
                            visit(item.id, ObjectKind::Blob)?;
                        }
                    }
                    Ok(())
                };
                if display_count {
                    recent.scan(route, data, entry)?;
                } else {
                    for row in fori_diff::TreeIter::<H>::new(data) {
                        entry(row?)?;
                    }
                }
            }
        }
        frontier.clear();
        std::mem::swap(&mut frontier, &mut next);
        depth += 1;
    }
    Ok(())
}
