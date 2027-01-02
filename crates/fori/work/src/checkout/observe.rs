//! An inspected directory is vacatable only after every visit accepts.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    #[verifier::prophetic]
    pub(super) open spec fn reader<S, E, F: Fn(&mut S) -> Result<Option<bool>, E>>(
        next: F, view: spec_fn(S) -> Seq<bool>,
    ) -> bool {
        &&& forall|s: &mut S| #[trigger] next.requires((s,))
        &&& forall|s: &mut S| #[trigger] next.ensures((s,), Ok(None)) ==> view(*s).len() == 0
        &&& forall|s: &mut S, b: bool| #[trigger] next.ensures((s,), Ok(Some(b))) ==>
            view(*s).len() > 0 && view(*s)[0] == b && view(*final(s)) == view(*s).skip(1)
    }

    pub(super) open spec fn accepted(entries: Seq<bool>) -> bool {
        forall|i: int| 0 <= i < entries.len() ==> #[trigger] entries[i]
    }

    proof fn head(entries: Seq<bool>)
        requires entries.len() > 0,
        ensures accepted(entries) <==> entries[0] && accepted(entries.skip(1)),
    {
        if accepted(entries) {
            assert forall|i: int| 0 <= i < entries.skip(1).len() implies #[trigger] entries.skip(1)[i] by {
                assert(entries.skip(1)[i] == entries[i + 1]);
            }
        } else if entries[0] && accepted(entries.skip(1)) {
            assert forall|i: int| 0 <= i < entries.len() implies #[trigger] entries[i] by {
                if i > 0 { assert(entries[i] == entries.skip(1)[i - 1]); }
            }
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires reader(next, view@),
    ensures ret is Ok ==> ret->Ok_0 == accepted(view@(*old(state))),
))]
#[inline]
pub(super) fn all<S, E>(
    state: &mut S,
    next: impl Fn(&mut S) -> Result<Option<bool>, E>,
    #[cfg(verus_only)] view: Ghost<FnSpec<(S,), Seq<bool>>>,
) -> Result<bool, E> {
    #[cfg_attr(verus_only, verus_spec(
        invariant reader(next, view@), accepted(view@(*state)) == accepted(view@(*old(state))),
        decreases view@(*state).len(),
    ))]
    loop {
        #[cfg(verus_only)]
        let prior: Ghost<Seq<bool>> = verus_exec_expr!(Ghost(view@(*state)));
        let Some(ok) = next(state)? else { return Ok(true) };
        #[cfg(verus_only)]
        proof! { head(prior@); }
        if !ok {
            return Ok(false);
        }
    }
}
