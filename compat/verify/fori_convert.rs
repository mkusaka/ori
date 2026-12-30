//! F54: raw row conversion and predecessor handoff.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/emit/convert.rs"]
mod convert;
use vstd::prelude::*;

verus! {
spec fn prior<P>(paths: Seq<P>, first: usize, previous: P, i: usize) -> P {
    if i == first { previous } else { paths[i-1] }
}

#[verifier::prophetic]
spec fn writer<P, E, F: FnMut(usize, P, bool) -> Result<P, E>>(
    paths: Seq<P>, first: usize, end: usize, previous: P, restart: bool, emit: F, fail: usize, error: E,
) -> bool {
    forall|i: usize, r: Result<P, E>, b: bool| first <= i < end && i <= fail && b == (restart && i == first) &&
        #[trigger] emit.ensures((i, prior(paths, first, previous, i), b), r) ==>
        r == if i == fail { Err(error) } else { Ok(paths[i as int]) }
}

// Restrict the writer only on calls with the correct predecessor and restart.
proof fn outcome<P, E, F: FnMut(usize, P, bool) -> Result<P, E>>(
    paths: Seq<P>, first: usize, end: usize, previous: P, restart: bool, emit: F,
    fail: usize, error: E, i: usize, result: Result<P, E>,
)
    requires first <= i <= end <= paths.len(), i <= fail,
        writer(paths, first, end, previous, restart, emit, fail, error),
        convert::chain(i, end, prior(paths, first, previous, i), restart && i == first, emit, result),
    ensures result == if fail < end { Err(error) } else { Ok(prior(paths, first, previous, end)) },
    decreases end - i,
{
    reveal_with_fuel(convert::chain, 2);
    if i < end {
        let args = (i, prior(paths, first, previous, i), restart && i == first);
        if result is Err && emit.ensures(args, Err(result->Err_0)) {
            assert(i == fail);
        } else {
            let path = choose|p: P| #[trigger] emit.ensures(args, Ok(p)) &&
                convert::chain((i + 1) as usize, end, p, false, emit, result);
            assert(path == paths[i as int]);
            outcome(paths, first, end, previous, restart, emit, fail, error, (i+1) as usize, result);
        }
    }
}

fn run<P: Copy, E, F: FnMut(usize, P, bool) -> Result<P, E>>(
    paths: &[P], first: usize, end: usize, previous: P, restart: bool, emit: F, fail: usize, error: E,
) -> (r: Result<P, E>)
    requires first <= end <= paths.len(), first <= fail,
        forall|i: usize, p: P, b: bool| first <= i < end && b == (restart && i == first) ==> #[trigger] emit.requires((i, p, b)),
        writer(paths@, first, end, previous, restart, emit, fail, error),
    ensures r == if fail < end { Err(error) } else { Ok(prior(paths@, first, previous, end)) },
{
    let result = convert::rows(first, end, previous, restart, emit);
    proof { outcome(paths@, first, end, previous, restart, emit, fail, error, first, result); }
    result
}

// A concrete writer rejects a stale predecessor or a restart inside the run.
// A fault at any requested row must win over every later row.
fn checked(paths: &[u32], first: usize, end: usize, previous: u32, restart: bool, fail: usize)
    requires first <= end <= paths.len(), first <= fail,
{
    let emit = |i: usize, p: u32, full: bool| -> (r: Result<u32, usize>)
        requires first <= i < end,
        ensures r == if p != prior(paths@, first, previous, i) || full != (restart && i == first) {
            Err(end)
        } else if i == fail { Err(i) } else { Ok(paths@[i as int]) },
        {
            let expected = if i == first { previous } else { paths[i - 1] };
            if p != expected || full != (restart && i == first) { Err(end) }
            else if i == fail { Err(i) }
            else { Ok(paths[i]) }
        };
    let result = run(paths, first, end, previous, restart, emit, fail, fail);
    assert(result is Err <==> fail < end);
    assert(result is Err ==> result->Err_0 == fail);
    assert(first == end ==> result == Ok(previous));
    assert(first < end && end <= fail ==> result == Ok(paths@[end - 1]));
}
}
