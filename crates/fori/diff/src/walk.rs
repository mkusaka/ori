use super::{Change, DIRECTORY, ReadTrees, TreeIter, base_name_compare};
use fori_core::{Error, HashKind, Id, Result};
use std::cmp::Ordering;

pub fn tree_to_tree<H: HashKind>(
    store: &impl ReadTrees<H>,
    old: Option<Id<H>>,
    new: Option<Id<H>>,
    mut emit: impl FnMut(Change<'_, H>) -> Result<()>,
) -> Result<()> {
    walk(store, old, new, &mut Vec::new(), &mut emit, 0, &mut Vec::new())
}

pub(super) type Buffers = (Vec<u8>, Vec<u8>);
pub(super) fn walk<H: HashKind>(
    store: &impl ReadTrees<H>,
    old: Option<Id<H>>,
    new: Option<Id<H>>,
    path: &mut Vec<u8>,
    emit: &mut impl FnMut(Change<'_, H>) -> Result<()>,
    depth: usize,
    pool: &mut Vec<Buffers>,
) -> Result<()> {
    if old == new {
        return Ok(());
    }
    if depth >= 128 {
        return Err(Error::unsupported("tree nesting exceeds 128 levels"));
    }
    let (mut left, mut right) = pool.pop().unwrap_or_default();
    left.clear();
    right.clear();
    if let Some(id) = old {
        store.read_tree(id, &mut left)?;
    }
    if let Some(id) = new {
        store.read_tree(id, &mut right)?;
    }
    let mut l = TreeIter::<H>::new(&left);
    let mut r = TreeIter::<H>::new(&right);
    let mut a = l.next().transpose()?;
    let mut b = r.next().transpose()?;
    let base = path.len();
    loop {
        let order = match (a, b) {
            (None, None) => break,
            (None, _) => Ordering::Greater,
            (_, None) => Ordering::Less,
            (Some(x), Some(y)) => base_name_compare(x.name, x.item.mode, y.name, y.item.mode),
        };
        let before = if order != Ordering::Greater {
            let e = a;
            a = l.next().transpose()?;
            e
        } else {
            None
        };
        let after = if order != Ordering::Less {
            let e = b;
            b = r.next().transpose()?;
            e
        } else {
            None
        };
        if before == after {
            continue;
        }
        let entry = before.or(after).ok_or_else(super::bad)?;
        path.truncate(base);
        path.extend_from_slice(entry.name);
        if entry.item.mode == DIRECTORY {
            path.push(b'/');
            walk(store, before.map(|e| e.item.id), after.map(|e| e.item.id), path, emit, depth + 1, pool)?;
        } else {
            emit(Change { unmerged: false, path, before: before.map(|e| e.item), after: after.map(|e| e.item) })?;
        }
    }
    path.truncate(base);
    pool.push((left, right));
    Ok(())
}
