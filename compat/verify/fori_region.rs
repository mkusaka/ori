//! F14: composing three-way merge line coordinates.
#[path = "../../crates/fori/diff/src/text/merge/region.rs"]
mod region;
use std::ops::Range;
use vstd::prelude::*;

verus! {
fn bridge(start: usize, end: usize, a: &Range<usize>, b: &Range<usize>)
    requires start <= end, start <= a.start <= end, end < b.start <= a.end, b.start <= b.end,
{
    let mut limit = end;
    let skipped = region::extend(&mut limit, b);
    assert(!skipped && limit == end);
    let first = region::extend(&mut limit, a);
    let second = region::extend(&mut limit, b);
    assert(first && second && limit >= a.end && limit >= b.end);
    assert(limit == a.end || limit == b.end);
}

fn consecutive(prev: usize, cursor: usize, base: &Range<usize>, next: &Range<usize>, old_end: usize, new_end: usize)
    requires
        prev <= base.start <= old_end <= base.end < next.start <= next.end,
        cursor + (base.start - prev) <= new_end,
        new_end + (next.end - old_end) <= usize::MAX,
{
    let changed = region::project(prev, cursor, base, Some((old_end, new_end)));
    let context = region::project(base.end, changed.end, next, None);
    assert(changed.end < context.start);
    assert(context.start - new_end == next.start - old_end);
    assert(context.end - new_end == next.end - old_end);
}

// One side changes the component, the other carries the base through unchanged.
// Derive the arithmetic bounds from the available context in each postimage.
fn one_sided(prev: usize, a: usize, b: usize, base: &Range<usize>, old_end: usize, new_end: usize,
             left_lines: usize, right_lines: usize)
    requires
        prev <= base.start <= old_end <= base.end,
        base.start - prev <= new_end - a,
        base.end - old_end <= left_lines - new_end,
        base.end - prev <= right_lines - b,
{
    let left = region::project(prev, a, base, Some((old_end, new_end)));
    let right = region::project(prev, b, base, None);
    assert(left.end <= left_lines && right.end <= right_lines);
    assert(left.start - a == right.start - b);
    assert(right.end - right.start == base.end - base.start);
    assert(left.end - left.start == (new_end - left.start) + (base.end - old_end));
}

fn insertion_and_deletion(at: usize, end: usize, cursor: usize, added: usize)
    requires at <= end, cursor + added <= usize::MAX,
{
    let empty = at..at;
    let mut limit = at;
    let accepted = region::extend(&mut limit, &empty);
    assert(accepted && limit == at);
    let inserted = region::project(at, cursor, &empty, Some((at, cursor + added)));
    let deleted = region::project(at, inserted.end, &(at..end), Some((end, inserted.end)));
    assert(inserted.start == cursor && inserted.end - inserted.start == added);
    assert(deleted.start == inserted.end && deleted.end == deleted.start);
}

fn refine(block: &Range<usize>, first: &Range<usize>, second: &Range<usize>)
    requires first.start <= first.end <= second.start <= second.end <= block.end - block.start,
{
    let a = region::absolute(block, first);
    let b = region::absolute(block, second);
    assert(a.end <= b.start);
    assert(b.start - a.end == second.start - first.end);
}
}
