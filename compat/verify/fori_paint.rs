//! F13: merge-base paint joins, propagation and frontier stopping rules.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/history/src/reach/paint.rs"]
mod paint;
use paint::{Goal, Side};
use vstd::prelude::*;

verus! {
fn arrivals(a: Side, b: Side, c: Side) {
    let ab = a.joined(b);
    let ba = b.joined(a);
    let aa = a.joined(a);
    let abc = ab.joined(c);
    let bc = b.joined(c);
    let regrouped = a.joined(bc);
    assert(ab == ba && aa == a && abc == regrouped);
    assert(abc == Side::Older <==> a == Side::Older || b == Side::Older || c == Side::Older);
}

fn stale_parent(existing: Side, goal: Goal, generation: u64, ceiling: u64) {
    let common = Side::Left.joined(Side::Right);
    let (candidate, inherit) = common.parents(goal, generation, ceiling);
    assert(candidate);
    if let Some(paint) = inherit {
        let ancestor = existing.joined(paint);
        let (again, next) = ancestor.parents(goal, generation, ceiling);
        assert(!again && next == Some(Side::Older));
    } else {
        assert(goal == Goal::First && generation < ceiling);
    }
}

fn frontier(goal: Goal, generation: u64, ceiling: u64, left: usize, right: usize, common: usize, live: usize) {
    let done = goal.stop(generation, ceiling, left, right, common, live);
    let swapped = goal.stop(generation, ceiling, right, left, common, live);
    assert(done == swapped);
    assert(common > 0 || (left > 0 && right > 0) ==> !done);
    assert(done && generation >= ceiling ==> goal != Goal::Counts && live <= 1 && left == 0 && right == 0);
    assert(done && goal == Goal::Counts ==> generation < ceiling && left == 0 && right == 0);
}
}
