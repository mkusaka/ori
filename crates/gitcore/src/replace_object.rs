//! Object replacement. Ported from replace-object.c.

use crate::hash::ObjectId;
use crate::oidset::OidMap;
use crate::repository::Repository;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// We allow "recursive" replacement. Only within reason, though.
const MAXREPLACEDEPTH: usize = 5;

/// Whether replace references should be respected process-wide, regardless of
/// which repository is being used at the time.
static READ_REPLACE_REFS: AtomicBool = AtomicBool::new(true);

pub fn disable_replace_refs() {
    READ_REPLACE_REFS.store(false, Relaxed);
}

pub fn replace_refs_enabled(r: &'static Repository) -> bool {
    // Without a git directory the repository has no objects or refs.
    READ_REPLACE_REFS.load(Relaxed) && r.has_git_dir() && r.settings().read_replace_refs
}

/// `prepare_replace_object()`
fn prepare_replace_object(r: &'static Repository) {
    let map = &r.objects().replace_map;
    if map.borrow().is_none() {
        let mut found = OidMap::default();
        crate::refs::for_each_replace_ref(r, &mut |original, replacement, name| {
            if found.insert(*original, *replacement).is_some() {
                die!("duplicate replace ref: {}", crate::usage::b(name));
            }
        });
        *map.borrow_mut() = Some(found);
    }
}

/// The name of the object that replaces `oid`, or `oid` itself.
pub fn lookup_replace_object(r: &'static Repository, oid: &ObjectId) -> ObjectId {
    if !replace_refs_enabled(r) {
        return *oid;
    }
    do_lookup_replace_object(r, oid)
}

/// `do_lookup_replace_object()`: always respects replace references.
pub fn do_lookup_replace_object(r: &'static Repository, oid: &ObjectId) -> ObjectId {
    prepare_replace_object(r);
    let map = r.objects().replace_map.borrow();
    let map = map.as_ref().expect("prepared above");
    let mut cur = oid;
    for _ in 0..MAXREPLACEDEPTH {
        match map.get(cur) {
            None => return *cur,
            Some(replacement) => cur = replacement,
        }
    }
    die!("replace depth too high for object {}", oid)
}
