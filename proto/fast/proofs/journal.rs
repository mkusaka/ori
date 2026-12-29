//! verus --crate-type=lib proofs/journal.rs: the journal is the source file that the daemon is built from.
#![feature(proc_macro_hygiene)]
use vstd::prelude::*;
#[path = "../src/journal.rs"]
mod journal;
use journal::Journal;
verus! {
/// `h` is all that ever happened: a path, or None where the watcher lost track.
pub open spec fn agrees(j: Journal, h: Seq<Option<Seq<u8>>>) -> bool {
    &&& h.len() == j.from + j.log@.len()
    &&& forall|i: int| 0 <= i < j.log@.len() ==> #[trigger] h[j.from + i] == Some(j.log@[i]@)
}
/// Nothing was lost after the moment `at`, and each path of a change after it is in the answer.
pub open spec fn told(answer: Seq<Vec<u8>>, h: Seq<Option<Seq<u8>>>, at: int) -> bool {
    &&& 0 <= at <= h.len()
    &&& forall|k: int| at <= k < h.len() ==> #[trigger] h[k] is Some && exists|i: int| 0 <= i < answer.len() && #[trigger] answer[i]@ == h[k]->0
}
}
