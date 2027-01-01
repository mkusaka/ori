//! The tree walk for callers that need the set of objects, not Git's order.
//! Each level is read in one batch, in pack order, which decodes far faster
//! than depth first. It believes the mode of a tree entry: enough to count
//! what would be shown or to check a copy, never to authorise a deletion or
//! the retirement of a pack, which ask every object for its type.
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_odb::{Batch, Body, ObjectStore};

/// Walk the trees of `frontier`, which the caller has already visited.
/// `visit` sees every entry but gitlinks and says whether it is new. Other
/// objects than trees are not read: the caller checks that they exist.
pub fn walk_trees<H: HashKind>(
    store: &ObjectStore<H>,
    mut frontier: Vec<Id<H>>,
    max_depth: usize,
    mut visit: impl FnMut(Id<H>, ObjectKind) -> Result<bool>,
) -> Result<()> {
    let mut next = Vec::new();
    let mut reader = store.reader();
    let mut batch = Batch::new(4 << 20);
    let mut bytes = Vec::new();
    let mut depth = 0usize;
    while !frontier.is_empty() {
        if depth > max_depth {
            return Err(Error::invalid("exceeded maximum allowed tree depth"));
        }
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
                        0o160000 => (),
                        fori_diff::DIRECTORY => {
                            if visit(item.id, ObjectKind::Tree)? {
                                next.push(item.id);
                            }
                        }
                        _ => {
                            visit(item.id, ObjectKind::Blob)?;
                        }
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
