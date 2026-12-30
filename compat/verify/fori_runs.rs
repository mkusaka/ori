//! F52: raw splice traversal, old boundaries and output block progress.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/offsets/block.rs"]
mod block;
#[path = "../../crates/fori/index/src/offsets/raw.rs"]
mod raw;
#[path = "../../crates/fori/index/src/offsets/records.rs"]
mod records;
#[path = "../../crates/fori/index/src/stat.rs"]
mod stat;
#[path = "../../crates/fori/index/src/stat_words.rs"]
mod stat_words;
#[path = "../../crates/fori/index/src/offsets/walk.rs"]
mod walk;
use vstd::prelude::*;

verus! {
// A path covers every row before the terminal cursor at the matching output
// ordinal. Only exhaustion can succeed; failure belongs to that cursor.
proof fn coverage<E, F: FnMut(usize, usize, usize) -> Result<usize, E>>(
    p: usize, end: usize, ordinal: usize, emit: F, result: Result<(), E>,
)
    requires p <= end, ordinal + (end - p) <= usize::MAX,
        walk::path(p, end, ordinal, emit, result),
    ensures exists|stop: usize| #[trigger] terminal(p, end, ordinal, emit, result, stop),
    decreases end - p,
{
    reveal_with_fuel(walk::path, 2);
    let args = (p, ordinal, (end - p) as usize);
    if p == end || (result is Err && emit.ensures(args, Err(result->Err_0))) {
        assert(terminal(p, end, ordinal, emit, result, p));
    } else {
        let n = choose|n: usize| #[trigger] emit.ensures(args, Ok(n)) && 0 < n <= end - p
            && ordinal + n <= usize::MAX
            && walk::path((p + n) as usize, end, (ordinal + n) as usize, emit, result);
        let next = (p + n) as usize;
        let out = (ordinal + n) as usize;
        coverage(next, end, out, emit, result);
        let stop = choose|stop: usize| terminal(next, end, out, emit, result, stop);
        assert forall|j: usize| p <= j < stop implies covers(p, end, ordinal, emit, stop, j) by {
            if j < next {
                assert(emit.ensures((p, (ordinal + (p - p)) as usize, (end - p) as usize), Ok(n)));
                assert(covers(p, end, ordinal, emit, stop, j));
            } else {
                assert(covers(next, end, out, emit, stop, j));
                let (a, m) = choose|a: usize, m: usize| next <= a <= j < a + m <= stop &&
                    #[trigger] emit.ensures((a, (out + (a - next)) as usize, (end - a) as usize), Ok(m));
                assert(emit.ensures((a, (ordinal + (a - p)) as usize, (end - a) as usize), Ok(m)));
            }
        }
        assert(terminal(p, end, ordinal, emit, result, stop));
    }
}

#[verifier::prophetic]
spec fn terminal<E, F: FnMut(usize, usize, usize) -> Result<usize, E>>(
    p: usize, end: usize, ordinal: usize, emit: F, result: Result<(), E>, stop: usize,
) -> bool {
    &&& p <= stop <= end
    &&& result is Ok <==> stop == end
    &&& result is Err ==> emit.ensures((stop, (ordinal + (stop - p)) as usize, (end - stop) as usize), Err(result->Err_0))
    &&& forall|j: usize| p <= j < stop ==> covers(p, end, ordinal, emit, stop, j)
}

#[verifier::prophetic]
spec fn covers<E, F: FnMut(usize, usize, usize) -> Result<usize, E>>(
    p: usize, end: usize, ordinal: usize, emit: F, stop: usize, j: usize,
) -> bool {
    exists|a: usize, n: usize| p <= a <= j < a + n <= stop &&
        #[trigger] emit.ensures((a, (ordinal + (a - p)) as usize, (end - a) as usize), Ok(n))
}

fn progress(starts: &[usize], i: usize, cursor: usize, end: usize, ordinal: usize,
    width: usize, entries: usize, offset: usize, data: &mut Vec<u8>)
    requires cursor < end, i <= starts@.len(),
        i < starts@.len() ==> cursor < starts@[i as int],
        ordinal + (end - cursor) <= entries,
{
    let (stop, _) = raw::clip(starts, i, cursor, end);
    let result = records::run(data, width, entries, ordinal, stop - cursor, offset);
    if let Some((n, restart)) = result {
        assert(0 < n <= end - cursor);
        assert(ordinal + n <= entries);
        assert(i < starts@.len() ==> cursor + n <= starts@[i as int]);
        assert(restart == (width > 0 && ordinal % width == 0));
    }
}
}
