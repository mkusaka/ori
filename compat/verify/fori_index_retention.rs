#![allow(dead_code)]
#![feature(proc_macro_hygiene)]

#[path = "../../crates/fori/index/src/splice/cuts.rs"]
mod cuts;
#[path = "../../crates/fori/index/src/splice/plan.rs"]
mod plan;
#[path = "../../crates/fori/commands/src/effects/index/order.rs"]
mod order;

use cuts::{Cut, gap, prefix};
use plan::{Piece, Source};
use vstd::prelude::*;

verus! {

// Bind the write argument to the ordered result already specified by the
// splice compiler. This witness writer returns the payload it receives.
fn route<T: Copy>(edits: &[Cut<T>], len: usize) -> (out: Option<(Vec<Piece<T>>, usize, bool)>)
    requires
        forall|i: int| 0 <= i < edits.len() ==> (#[trigger] edits@[i]).range.start <= edits@[i].range.end <= len,
        len + edits.len() <= usize::MAX,
    ensures out is Some, ({
        let (pieces, count, _) = out->Some_0;
        let p = gap(prefix(edits@, edits.len() as int), len);
        pieces@ == p.0 && count == p.1 && plan::valid(pieces@, count)
    }),
{
    let built = cuts::build(edits, len, |_s: &Source<T>| -> (ret: bool) ensures !ret { false });
    let write = |candidate: Option<(Vec<Piece<T>>, usize, bool)>| -> (ret: Result<(Vec<Piece<T>>, usize, bool), ()>)
        ensures ret is Ok <==> candidate is Some,
            ret is Ok ==> ret->Ok_0 == candidate->Some_0,
    { candidate.ok_or(()) };
    order::write_encoded(built, || (), write).ok()
}

}
