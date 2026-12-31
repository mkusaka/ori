//! F03: geometric retirement eligibility and checks after withdrawing the index.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/commands/src/repack/retirement.rs"]
mod retirement;

use vstd::prelude::*;

verus! {
// Inventory position determines ownership before sorting; rank determines copying after sorting.
fn rollup(slot: usize, local: usize, marked: bool, rank: usize, cut: usize, delete: bool)
    -> (ret: (bool, bool))
    ensures
        ret.0 == (rank < cut),
        ret.1 == (slot < local && !marked && rank < cut && delete),
{
    let borrowed = retirement::borrowed(slot, local);
    retirement::geometric(rank, cut, delete, retirement::protected(marked, borrowed))
}

fn distinct(same_path: bool, verified: bool) -> (ret: bool)
    ensures ret == (!same_path && verified),
{
    retirement::replacement(same_path, || -> (ok: bool)
        ensures ok == verified,
    { verified })
}

fn recheck<E: Copy>(current: bool, index: Result<bool, E>, bitmap: Result<bool, E>) -> (ret: Result<bool, E>)
    ensures
        (ret == Ok(true)) == (current && index == Ok(true) && bitmap == Ok(true)),
        !current ==> ret == Ok(false),
        current && index != Ok(true) ==> ret == index,
        current && index == Ok(true) ==> ret == bitmap,
{
    retirement::unpublished(current, || -> (i: Result<bool, E>)
        ensures i == index,
    { index }, || -> (b: Result<bool, E>)
        ensures b == bitmap,
    { bitmap })
}

fn obsolete(active: bool, current: bool, marked: bool) -> (ret: Option<bool>)
    ensures ret == (if active { Some(false) } else if current { Some(!marked) } else { None }),
{
    retirement::sidecar(active, || -> (c: bool)
        ensures c == current,
    { current }, || -> (m: bool)
        ensures m == marked,
    { marked })
}
}
