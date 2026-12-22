//! Trees. Ported from tree.c.

use crate::alloc::TreeRef;
use crate::hash::ObjectId;
use crate::object::{Object, ObjectType};
use crate::repository::Repository;
use std::cell::RefCell;
use std::rc::Rc;

#[repr(C)]
pub struct Tree {
    pub object: Object,
    pub(crate) body: TreeBody,
}

#[derive(Default)]
pub struct TreeBody {
    buffer: RefCell<Option<Rc<Vec<u8>>>>,
}

impl Tree {
    /// `tree->buffer`; stays valid after [`TreeRef::free_buffer`].
    pub fn buffer(&self) -> Option<Rc<Vec<u8>>> {
        self.body.buffer.borrow().clone()
    }

    pub fn set_buffer(&self, buffer: Option<Rc<Vec<u8>>>) {
        *self.body.buffer.borrow_mut() = buffer;
    }
}

pub fn lookup_tree(r: &'static Repository, oid: &ObjectId) -> Option<TreeRef> {
    match r.lookup_object(oid) {
        None => Some(r.parsed_objects.create(|a| a.alloc_tree_node(oid).obj()).as_tree().expect("new tree")),
        Some(obj) => obj.as_type(ObjectType::Tree, false)?.as_tree(),
    }
}

impl TreeRef {
    /// `parse_tree_buffer()`; takes the buffer over unless already parsed.
    pub fn parse_buffer(self, buffer: Vec<u8>) -> i32 {
        if self.object.parsed() {
            return 0;
        }
        self.object.set_parsed(true);
        self.set_buffer(Some(Rc::new(buffer)));
        0
    }

    /// `free_tree_buffer()`
    pub fn free_buffer(self) {
        self.set_buffer(None);
        self.object.set_parsed(false);
    }

    /// `repo_parse_tree_gently()`
    pub fn parse_gently(self, _r: &'static Repository, _quiet_on_missing: bool) -> i32 {
        die!("not ported: parsing the tree {}", self.object.oid)
    }

    pub fn parse(self, r: &'static Repository) -> i32 {
        self.parse_gently(r, false)
    }
}
