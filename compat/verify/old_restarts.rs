//! F45/F129: locate the first old restart strictly after the source cursor.
use super::{raw, table};
use vstd::prelude::*;

verus! {
#[verifier::opaque]
pub(super) open spec fn sorted(starts: Seq<usize>, entries: usize) -> bool {
    table::ordered(starts, entries)
}

proof fn increasing(starts: Seq<usize>, entries: usize, j: int, k: int)
    requires sorted(starts, entries), 0 <= j < k < starts.len(),
    ensures starts[j] < starts[k],
    decreases k - j,
{
    reveal(sorted);
    if j + 1 < k { increasing(starts, entries, j, k - 1); }
}

pub(super) open spec fn partition(starts: Seq<usize>, cursor: usize, i: usize) -> bool {
    &&& i <= starts.len()
    &&& forall|j: int| 0 <= j < starts.len() ==> (#[trigger] starts[j] <= cursor <==> j < i)
}

// A checked witness for the standard partition_point call in the emitter.
pub(super) fn search(starts: &[usize], entries: usize, cursor: usize) -> (i: usize)
    requires sorted(starts@, entries),
    ensures partition(starts@, cursor, i),
{
    let mut lo = 0usize;
    let mut hi = starts.len();
    while lo < hi
        invariant lo <= hi <= starts.len(), sorted(starts@, entries),
            forall|j: int| 0 <= j < lo ==> #[trigger] starts@[j] <= cursor,
            forall|j: int| hi <= j < starts.len() ==> #[trigger] starts@[j] > cursor,
        decreases hi - lo,
    {
        let mid = lo + (hi - lo) / 2;
        if raw::before(starts[mid], cursor) {
            assert forall|j: int| 0 <= j < mid implies #[trigger] starts@[j] <= cursor by {
                increasing(starts@, entries, j, mid as int);
            }
            lo = mid + 1;
        } else {
            assert forall|j: int| mid < j < starts.len() implies #[trigger] starts@[j] > cursor by {
                increasing(starts@, entries, mid as int, j);
            }
            hi = mid;
        }
    }
    lo
}

pub(super) fn clip(starts: &[usize], i: usize, cursor: usize, end: usize, entries: usize)
    -> (result: (usize, bool))
    requires cursor < end <= entries, partition(starts@, cursor, i), sorted(starts@, entries),
    ensures cursor < result.0 <= end, result.1 == starts@.contains(cursor),
        result.1 ==> i > 0 && starts@[i-1] == cursor,
        result.0 < end ==> i < starts.len() && starts@[i as int] == result.0 && starts@.contains(result.0),
        forall|j: int| 0 <= j < starts.len() ==> !(cursor < #[trigger] starts@[j] < result.0),
{
    let (stop, restart) = raw::clip(starts, i, cursor, end);
    assert forall|j: int| 0 <= j < starts.len() implies !(cursor < #[trigger] starts@[j] < stop) by {
        if i < j { increasing(starts@, entries, i as int, j); }
    }
    assert forall|j: int| 0 <= j < starts.len() && #[trigger] starts@[j] == cursor implies restart by {
        if j < i - 1 { increasing(starts@, entries, j, i - 1); }
    }
    if restart { assert(starts@[i-1] == cursor); }
    if stop < end { assert(starts@[i as int] == stop); }
    (stop, restart)
}
}
