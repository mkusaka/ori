//! F01: cruft root selection for both loose blob discovery and traversal.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/commands/src/repack/cruft/selection.rs"]
mod selection;

use vstd::prelude::*;

verus! {
// Instantiate the callback contract with an arbitrary, fixed membership answer.
fn select<T: Copy>(id: T, age: u32, expiry: u64, live: bool, tip: bool) -> (ret: Option<T>)
    ensures ret == if live || (!tip && age <= expiry) { None } else { Some(id) },
{
    selection::root(id, age, expiry, live, || -> (member: bool)
        ensures member == tip,
    { tip })
}
}
