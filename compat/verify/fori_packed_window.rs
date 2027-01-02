#![allow(dead_code)]
#![feature(proc_macro_hygiene)]

#[path = "../../crates/fori/refs/src/packed/window/search.rs"]
mod search;

use vstd::prelude::*;

verus! {

// A lower bound in the full parse partitions the records into two classes.
proof fn record_brackets(
    boundaries: Seq<u64>, cut: int, record: int, mid: u64, before: bool,
)
    requires
        0 <= cut < boundaries.len(),
        0 <= record < record + 1 < boundaries.len(),
        forall|i: int, j: int| 0 <= i <= j < boundaries.len() ==> boundaries[i] <= boundaries[j],
        boundaries[record] <= mid < boundaries[record + 1],
        before <==> record < cut,
    ensures
        before ==> mid < boundaries[record + 1] <= boundaries[cut],
        !before ==> boundaries[cut] <= boundaries[record] <= mid,
{}

}
