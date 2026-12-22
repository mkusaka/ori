//! Annotated tags. Ported from tag.c.

use crate::alloc::{ObjectRef, TagRef};
use crate::hash::ObjectId;
use crate::object::{Object, ObjectType};
use crate::repository::{Repository, leak};
use std::cell::Cell;

#[repr(C)]
pub struct Tag {
    pub object: Object,
    pub(crate) body: TagBody,
}

#[derive(Default)]
pub struct TagBody {
    tagged: Cell<Option<ObjectRef>>,
    tag: Cell<Option<&'static [u8]>>,
    date: Cell<u64>,
}

impl Tag {
    pub fn tagged(&self) -> Option<ObjectRef> {
        self.body.tagged.get()
    }

    pub fn set_tagged(&self, obj: Option<ObjectRef>) {
        self.body.tagged.set(obj);
    }

    /// The name; `None` before parsing.
    pub fn tag(&self) -> Option<&'static [u8]> {
        self.body.tag.get()
    }

    pub fn set_tag(&self, name: Option<&[u8]>) {
        self.body.tag.set(name.map(|n| leak(n.to_vec())));
    }

    pub fn date(&self) -> u64 {
        self.body.date.get()
    }

    pub fn set_date(&self, date: u64) {
        self.body.date.set(date);
    }
}

pub fn lookup_tag(r: &'static Repository, oid: &ObjectId) -> Option<TagRef> {
    match r.lookup_object(oid) {
        None => Some(r.parsed_objects.create(|a| a.alloc_tag_node(oid).obj()).as_tag().expect("new tag")),
        Some(obj) => obj.as_type(ObjectType::Tag, false)?.as_tag(),
    }
}

impl TagRef {
    /// `parse_tag_buffer()`
    pub fn parse_buffer(self, _r: &'static Repository, _data: &[u8]) -> i32 {
        die!("not ported: parsing the tag {}", self.object.oid)
    }
}
