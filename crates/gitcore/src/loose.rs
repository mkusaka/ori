//! The map between the names of loose objects in two hash algorithms. To be
//! ported from loose.c.

use crate::hash::ObjectId;
use crate::odb::source_loose::OdbSourceLoose;

/// `struct loose_object_map`
#[derive(Default)]
pub struct LooseObjectMap {}

/// `loose_object_map_load()`
pub fn loose_object_map_load(_loose: &'static OdbSourceLoose) {}

/// `repo_add_loose_object_map()`
pub fn add_loose_object_map(_loose: &'static OdbSourceLoose, oid: &ObjectId, _compat_oid: &ObjectId) -> i32 {
    die!("not ported: recording the compatibility name of {}", oid)
}
