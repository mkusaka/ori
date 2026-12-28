use super::{Change, Trees, build::snapshot, tree_to_tree};
use fori_core::{HashKind, Id, ObjectKind, Result, hash_object};
use fori_index::Index;
use std::{cell::RefCell, collections::BTreeMap};

// Never publish objects just to compare the staged snapshot. Valid TREE nodes
// name real objects and equal subtrees need neither a read nor a temporary copy.
struct Overlay<'a, H: HashKind, S> {
    store: &'a S,
    changed: RefCell<BTreeMap<Id<H>, Vec<u8>>>,
}
impl<H: HashKind, S: Trees<H>> Trees<H> for Overlay<'_, H, S> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if let Some(data) = self.changed.borrow().get(&id) {
            out.extend_from_slice(data);
            Ok(())
        } else {
            self.store.read_tree(id, out)
        }
    }
    fn write_tree(&self, data: &[u8]) -> Result<Id<H>> {
        let id = hash_object(ObjectKind::Tree, data)?;
        self.changed.borrow_mut().entry(id).or_insert_with(|| data.to_vec());
        Ok(id)
    }
}
/// Porcelain (`diff --cached`) hides intent-to-add entries.
pub fn tree_to_index<H: HashKind>(
    store: &impl Trees<H>,
    old: Option<Id<H>>,
    index: &Index<H>,
    emit: impl FnMut(Change<'_, H>) -> Result<()>,
) -> Result<()> {
    compare::<H, false>(store, old, index, emit)
}
/// Plumbing (`diff-index --cached`) includes intent-to-add entries.
pub fn diff_index<H: HashKind>(
    store: &impl Trees<H>,
    old: Option<Id<H>>,
    index: &Index<H>,
    emit: impl FnMut(Change<'_, H>) -> Result<()>,
) -> Result<()> {
    compare::<H, true>(store, old, index, emit)
}
fn compare<H: HashKind, const INTENT: bool>(
    store: &impl Trees<H>,
    old: Option<Id<H>>,
    index: &Index<H>,
    mut emit: impl FnMut(Change<'_, H>) -> Result<()>,
) -> Result<()> {
    // A sparse index may itself contain directories that require a tree walk.
    if index.extension(b"sdir").is_none() {
        return super::direct::compare::<H, INTENT>(store, old, index, emit);
    }
    let view = Overlay { store, changed: RefCell::default() };
    let mut conflicts = Vec::new();
    let staged = snapshot::<H, INTENT>(&view, index, Some(&mut conflicts))?;
    let mut paths = conflicts.split(|&c| c == 0).filter(|p| !p.is_empty()).peekable();
    tree_to_tree(&view, old, Some(staged), |change| {
        while let Some(path) = paths.next_if(|&p| p <= change.path) {
            while paths.next_if_eq(&path).is_some() {}
            let same = path == change.path;
            emit(Change { unmerged: true, path, before: if same { change.before } else { None }, after: None })?;
            if same {
                return Ok(());
            }
        }
        emit(change)
    })?;
    while let Some(path) = paths.next() {
        while paths.next_if_eq(&path).is_some() {}
        emit(Change { unmerged: true, path, before: None, after: None })?;
    }
    Ok(())
}
