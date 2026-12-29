//! F10: shared pack and multi-pack index lower bound.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/odb/src/table/search.rs"]
mod search;
use std::cmp::Ordering;
use vstd::prelude::*;

verus! {
// All rows before first are smaller; [first, past) is the run of equal IDs.
fn bucket(start: usize, first: usize, past: usize, end: usize)
    requires start <= first <= past <= end,
{
    let compare = |i: usize| -> (v: Result<Ordering, ()>)
        requires start <= i < end,
        ensures v == Ok(if i < first { Ordering::Less } else if i < past { Ordering::Equal } else { Ordering::Greater }),
    {
        Ok(if i < first { Ordering::Less } else if i < past { Ordering::Equal } else { Ordering::Greater })
    };
    let result = search::lower_bound(start, end, compare);
    assert(search::partition(compare, start, end, first, first < past));
    assert(result == Ok((first, first < past)));
}

fn unreadable(start: usize, end: usize, error: u64)
    requires start < end,
{
    let result = search::lower_bound(start, end, |i: usize| -> (v: Result<Ordering, u64>)
        requires start <= i < end,
        ensures v == Err(error),
    { Err(error) });
    assert(result == Err(error));
}
}
