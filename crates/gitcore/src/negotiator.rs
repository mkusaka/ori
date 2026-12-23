//! The negotiation algorithms of a fetch. Ported from negotiator/.

pub mod default;
pub mod noop;
pub mod skipping;

use crate::commit::clear_commit_marks;
use crate::refs::get_main_ref_store;
use crate::repository::Repository;
use crate::tag::deref_tag;

// Remember to update object flag allocation in object.rs
/// Both us and the server know that both parties have this object.
const COMMON: u32 = 1 << 2;
/// This commit has entered the priority queue.
const SEEN: u32 = 1 << 4;
/// This commit has left the priority queue.
const POPPED: u32 = 1 << 5;

/// Clears marks of an earlier negotiation.
fn clear_marks(r: &'static Repository, marks: u32) {
    get_main_ref_store(r).for_each_ref(&mut |reference| {
        let o = deref_tag(r, r.parse_object(&reference.oid), Some(reference.name));
        if let Some(commit) = o.and_then(|o| o.as_commit()) {
            clear_commit_marks(commit, marks);
        }
        0
    });
}
