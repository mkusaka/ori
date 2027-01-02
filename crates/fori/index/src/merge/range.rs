//! Range consumed by a put at a numbered stage.
use std::ops::Range;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires first <= len@, merged ==> first < len@,
        !merged ==> lower.requires(()),
        forall|n: usize| !merged && #[trigger] lower.ensures((), n) ==>
            first <= n <= len@ && matches.requires((n,)) && (matches.ensures((n,), true) ==> n < len@),
    ensures first <= ret.start <= ret.end <= len@,
        merged ==> ret.start == first && ret.end == first + 1,
        !merged ==> lower.ensures((), ret.start) && ret.end - ret.start <= 1 &&
            matches.ensures((ret.start,), ret.end != ret.start),
))]
#[inline]
pub(super) fn numbered(
    first: usize,
    merged: bool,
    lower: impl FnOnce() -> usize,
    matches: impl FnOnce(usize) -> bool,
    #[cfg(verus_only)] len: Ghost<usize>,
) -> Range<usize> {
    let n = if merged {
        first
    } else {
        let n = lower();
        #[cfg(verus_only)]
        proof! { assert(lower.ensures((), n)); }
        n
    };
    let end = n + if merged || matches(n) { 1 } else { 0 };
    n..end
}
