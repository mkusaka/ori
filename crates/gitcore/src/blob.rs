//! Blobs. Ported from blob.c.

use crate::alloc::BlobRef;
use crate::hash::ObjectId;
use crate::object::{Object, ObjectType};
use crate::repository::Repository;

#[repr(C)]
pub struct Blob {
    pub object: Object,
    pub(crate) body: BlobBody,
}

#[derive(Default)]
pub struct BlobBody;

pub fn lookup_blob(r: &'static Repository, oid: &ObjectId) -> Option<BlobRef> {
    match r.lookup_object(oid) {
        None => Some(r.parsed_objects.create(|a| a.alloc_blob_node(oid).obj()).as_blob().expect("new blob")),
        Some(obj) => obj.as_type(ObjectType::Blob, false)?.as_blob(),
    }
}

impl BlobRef {
    /// `parse_blob_buffer()`
    pub fn parse_buffer(self) {
        self.object.set_parsed(true);
    }
}
