//! Advance a raw splice piece in nonempty runs, preserving its output ordinal.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    #[verifier::prophetic]
    pub(crate) open spec fn allowed<E, F: FnMut(usize, usize, usize) -> Result<usize, E>>(
        start: usize, end: usize, first: usize, emit: F,
    ) -> bool {
        &&& forall|p: usize| start <= p < end ==>
            #[trigger] emit.requires((p, (first + (p - start)) as usize, (end - p) as usize))
        &&& forall|p: usize, n: usize| start <= p < end &&
            #[trigger] emit.ensures((p, (first + (p - start)) as usize, (end - p) as usize), Ok(n))
            ==> 0 < n <= end - p
    }

    // Each step consumes one contiguous source interval and the same output interval.
    #[verifier::prophetic]
    pub(crate) open spec fn path<E, F: FnMut(usize, usize, usize) -> Result<usize, E>>(
        p: usize, end: usize, ordinal: usize, emit: F, result: Result<(), E>,
    ) -> bool
        decreases (end - p) as nat,
    {
        if p == end { result == Ok(()) }
        else {
            let args = (p, ordinal, (end - p) as usize);
            ||| result is Err && emit.ensures(args, Err(result->Err_0))
            ||| exists|n: usize| #[trigger] emit.ensures(args, Ok(n)) && 0 < n <= end - p
                && ordinal + n <= usize::MAX
                && path((p + n) as usize, end, (ordinal + n) as usize, emit, result)
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires start <= end, first + (end - start) <= usize::MAX,
        allowed(start, end, first, emit),
    ensures path(start, end, first, emit, ret),
))]
#[inline]
pub(crate) fn runs<E, F: FnMut(usize, usize, usize) -> Result<usize, E>>(
    start: usize,
    end: usize,
    first: usize,
    emit: F,
) -> Result<(), E> {
    let mut step = emit;
    let mut cursor = start;
    #[cfg_attr(verus_only, verus_spec(
        invariant start <= cursor <= end, first + (end - start) <= usize::MAX,
            step == emit, allowed(start, end, first, emit),
            forall|r: Result<(), E>| #[trigger] path(cursor, end, (first + (cursor - start)) as usize, emit, r)
                ==> path(start, end, first, emit, r),
        decreases end - cursor,
    ))]
    while cursor < end {
        let ordinal = first + (cursor - start);
        let len = match step(cursor, ordinal, end - cursor) {
            Ok(n) => n,
            Err(e) => {
                #[cfg(verus_only)]
                proof! { assert(path(cursor, end, ordinal, emit, Err(e))); }
                return Err(e);
            }
        };
        #[cfg(verus_only)]
        proof! {
            assert forall|r: Result<(), E>| #[trigger] path((cursor + len) as usize, end, (ordinal + len) as usize, emit, r)
                implies path(start, end, first, emit, r) by {
                assert(emit.ensures((cursor, ordinal, (end - cursor) as usize), Ok(len)));
                assert(path(cursor, end, ordinal, emit, r));
            }
        }
        cursor += len;
    }
    #[cfg(verus_only)]
    proof! { assert(path(cursor, end, (first + (cursor - start)) as usize, emit, Ok(()))); }
    Ok(())
}
