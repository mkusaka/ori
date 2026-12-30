//! F40: split writer frontier, delta count and rollover numerator.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/split/merge.rs"]
mod merge;
#[path = "../../crates/fori/index/src/split/policy.rs"]
mod policy;
#[path = "../../crates/fori/index/src/split/tally.rs"]
mod tally;
use std::cmp::Ordering;
use tally::{Step, increment, step};
use vstd::prelude::*;

verus! {
fn frontier(removed: bool, order: Ordering, stage: u8, base: u8) -> (r: Step)
    ensures r == Step::Delete <==> removed || order == Ordering::Greater || order == Ordering::Equal && stage > base,
        r == Step::Add <==> !removed && (order == Ordering::Less || order == Ordering::Equal && stage < base),
        r == Step::Match <==> !removed && order == Ordering::Equal && stage == base,
{
    step(removed, || -> (r: Ordering) requires !removed, ensures r == order, { order }, stage, base)
}

// A deleted slot cannot consume its namesake. At the next larger key that
// same logical row is an addition, even when only the stage changed.
fn recreated(stage: u8, later: u8) {
    let old = frontier(true, Ordering::Equal, stage, stage);
    assert(old == Step::Delete);
    let next = frontier(false, Ordering::Less, stage, later);
    assert(next == Step::Add);
    if stage < later {
        let conflict = frontier(false, Ordering::Equal, stage, later);
        assert(conflict == Step::Add);
    }
}

// Preserve the count partition across an arbitrary sequence of encoded rows.
fn partition(events: &[bool])
    requires events@.len() <= u32::MAX,
{
    let mut count = 0u32;
    let mut added = 0u32;
    let mut i = 0usize;
    let ghost mut additions = 0int;
    let ghost mut replacements = 0int;
    while i < events.len()
        invariant i <= events@.len() <= u32::MAX,
            0 <= additions == added, 0 <= replacements,
            count == i == additions + replacements,
        decreases events@.len() - i,
    {
        let addition = events[i];
        let Some(pair) = increment(count, added, addition) else { assert(false); return };
        count = pair.0;
        added = pair.1;
        proof {
            if addition { additions = additions + 1; }
            else { replacements = replacements + 1; }
        }
        i += 1;
    }
    assert(count == events@.len() && count - added == replacements);
}

fn rollover(rows: usize, count: u32, added: u32, percent: u8, addition: bool)
    requires added <= count < rows <= u32::MAX, 0 < percent <= 100,
{
    let Some((new_count, new_added)) = increment(count, added, addition) else { assert(false); return };
    assert(new_added <= new_count <= rows);
    let result = policy::select(Some(1u8), rows, percent, |id: u8| -> (r: Result<(u8, u32), ()>)
        ensures r == Ok((id, new_added)),
    { Ok((id, new_added)) });
    assert(result == Ok(Some(1u8)) <==> (added + if addition { 1int } else { 0int }) * 100 <= rows * percent);
    assert(result == Ok(None) <==> new_added * 100 > rows * percent);
}
}
