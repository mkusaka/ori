use super::{Change, Trees, tree_to_tree, trees_from_index};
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
pub fn tree_to_index<H: HashKind>(
    store: &impl Trees<H>,
    old: Option<Id<H>>,
    index: &Index<H>,
    emit: impl FnMut(Change<'_, H>) -> Result<()>,
) -> Result<()> {
    let view = Overlay { store, changed: RefCell::default() };
    let staged = trees_from_index(&view, index)?;
    tree_to_tree(&view, old, Some(staged), emit)
}
