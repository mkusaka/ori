//! Re-encode a run when the source and destination use different path formats.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    #[verifier::prophetic]
    pub(super) open spec fn chain<P, E, F: FnMut(usize, P, bool) -> Result<P, E>>(
        i: usize, end: usize, previous: P, restart: bool, emit: F, result: Result<P, E>,
    ) -> bool
        decreases (end - i) as nat,
    {
        if i >= end { result == Ok(previous) }
        else {
            ||| result is Err && emit.ensures((i, previous, restart), Err(result->Err_0))
            ||| exists|path: P| #[trigger] emit.ensures((i, previous, restart), Ok(path)) &&
                chain((i + 1) as usize, end, path, false, emit, result)
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires first <= end,
        forall|i: usize, p: P, b: bool| first <= i < end && b == (restart && i == first) ==> #[trigger] emit.requires((i, p, b)),
    ensures chain(first, end, previous, restart, emit, ret),
))]
#[inline]
pub(super) fn rows<P: Copy, E, F: FnMut(usize, P, bool) -> Result<P, E>>(
    first: usize,
    end: usize,
    previous: P,
    restart: bool,
    emit: F,
) -> Result<P, E> {
    let mut step = emit;
    let mut prior = previous;
    let mut i = first;
    #[cfg_attr(verus_only, verus_spec(
        invariant first <= i <= end, step == emit,
            forall|j: usize, p: P, b: bool| first <= j < end && b == (restart && j == first) ==> #[trigger] emit.requires((j, p, b)),
            forall|r: Result<P, E>, b: bool| b == (restart && i == first) && #[trigger] chain(i, end, prior, b, emit, r)
                ==> chain(first, end, previous, restart, emit, r),
        decreases end - i,
    ))]
    while i < end {
        let full = restart && i == first;
        let next = match step(i, prior, full) {
            Ok(path) => path,
            Err(e) => {
                #[cfg(verus_only)]
                proof! { assert(chain(i, end, prior, full, emit, Err(e))); }
                return Err(e);
            }
        };
        #[cfg(verus_only)]
        proof! {
            assert forall|r: Result<P, E>| #[trigger] chain((i + 1) as usize, end, next, false, emit, r)
                implies chain(first, end, previous, restart, emit, r) by {
                assert(emit.ensures((i, prior, full), Ok(next)));
                assert(chain(i, end, prior, full, emit, r));
            }
        }
        prior = next;
        i += 1;
    }
    #[cfg(verus_only)]
    proof! { assert(chain(i, end, prior, restart && i == first, emit, Ok(prior))); }
    Ok(prior)
}
