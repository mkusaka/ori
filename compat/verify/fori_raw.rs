//! F45: raw index splice boundaries and relocated offsets.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/offsets/block.rs"]
mod block;
#[path = "../../crates/fori/index/src/offsets/raw.rs"]
mod raw;
#[path = "../../crates/fori/index/src/offsets/table.rs"]
mod table;
use vstd::prelude::*;

verus! {
proof fn increasing(starts: Seq<usize>, entries: usize, j: int, k: int)
    requires table::ordered(starts, entries), 0 <= j < k < starts.len(),
    ensures starts[j] < starts[k],
    decreases k - j,
{
    if j + 1 < k { increasing(starts, entries, j, k - 1); }
}

// The standard partition search supplies i; the slice satisfies F44.
fn boundaries(starts: &[usize], i: usize, cursor: usize, end: usize, width: usize, ordinal: usize, entries: usize)
    requires cursor < end <= entries, i <= starts@.len(), table::ordered(starts@, entries),
        forall|j: int| 0 <= j < starts@.len() ==> (#[trigger] starts@[j] <= cursor <==> j < i),
{
    let (stop, restart) = raw::clip(starts, i, cursor, end);
    assert(cursor < stop <= end);
    let (len, _) = block::run(width, ordinal, stop - cursor);
    let next = cursor + len;
    assert(cursor < next <= end);
    assert forall|j: int| 0 <= j < starts@.len() implies
        !(cursor < #[trigger] starts@[j] < next) by {
        if i < j { increasing(starts@, entries, i as int, j); }
    }
    assert forall|j: int| 0 <= j < starts@.len() && #[trigger] starts@[j] == cursor implies restart by {
        if j < i - 1 { increasing(starts@, entries, j, i - 1); }
    }
    if restart { assert(starts@[i-1] == cursor); }
    if stop < end { assert(starts@[i as int] == stop); }
}

fn relocated(rows: &[u32], from: usize, base: usize, out: &mut Vec<u32>) {
    let start = out.len();
    let project = |v: &u32| -> (r: u32) ensures r == *v, { *v };
    let result = raw::relocate(rows, project, from, base, out);
    proof {
        let n = out@.len() - start;
        assert(result is Some <==> n == rows@.len());
        assert forall|i: int| 0 <= i < n implies
            #[trigger] out@[start + i] + from == base + rows@[i] && rows@[i] >= from by {
            assert(raw::shifted(rows@[i], project, from, base, out@[start + i]));
        }
        if result is None {
            assert(rows@[n] < from || base + rows@[n] > u32::MAX + from);
        }
        assert forall|i: int, j: int| 0 <= i < j < n implies
            out@[start + j] - out@[start + i] == rows@[j] - rows@[i] by { }
    }
}
}
