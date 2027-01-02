//! Gate destructive effects using their latest observations.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires same ==> ours.requires(()), ours.ensures((), true) ==> !ours.ensures((), false),
    ensures
        !same ==> ret is None,
        same && ours.ensures((), false) ==> ret is None,
        same && ours.ensures((), true) ==> ret == Some(existed),
        ret is Some ==> same && ours.ensures((), true) && ret == Some(existed),
))]
#[inline]
pub(crate) fn patch(same: bool, ours: impl FnOnce() -> bool, existed: bool) -> Option<bool> {
    if !same || !ours() { None } else { Some(existed) }
}

#[cfg_attr(verus_only, verus_verify)]
pub(crate) enum Leaf {
    Remove,
    AlreadyRemoved,
    PruneOnly,
    Changed,
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|a: A, b: B| #[trigger] matches.requires((a, b)),
    ensures match (observed, expected) {
        (Some(a), Some(b)) => (ret is Remove || ret is Changed) && matches.ensures((a, b), ret is Remove),
        (None, Some(_)) => ret is AlreadyRemoved,
        (None, None) => ret is PruneOnly,
        _ => ret is Changed,
    },
))]
#[inline]
pub(crate) fn leaf<A, B>(observed: Option<A>, expected: Option<B>, matches: impl FnOnce(A, B) -> bool) -> Leaf {
    match (observed, expected) {
        (Some(a), Some(b)) => {
            if matches(a, b) {
                Leaf::Remove
            } else {
                Leaf::Changed
            }
        }
        (None, Some(_)) => Leaf::AlreadyRemoved,
        (None, None) => Leaf::PruneOnly,
        _ => Leaf::Changed,
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires observed == expected ==> directory.requires(()),
    ensures ret ==> observed == expected && directory.ensures((), true),
        observed != expected ==> !ret,
        observed == expected ==> directory.ensures((), ret),
))]
#[inline]
pub(crate) fn same_directory(observed: (i128, u64), expected: (i128, u64), directory: impl FnOnce() -> bool) -> bool {
    observed.0 == expected.0 && observed.1 == expected.1 && directory()
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires overwrite ==> replace.requires(()), !overwrite ==> create.requires(()),
    ensures overwrite ==> replace.ensures((), ret), !overwrite ==> create.ensures((), ret),
))]
#[inline]
pub(crate) fn publish<T, E>(
    overwrite: bool,
    replace: impl FnOnce() -> Result<T, E>,
    create: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    if overwrite { replace() } else { create() }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        source is Ok ==> destination.requires(()),
        forall|d: D| source is Ok && #[trigger] destination.ensures((), Ok(d)) ==>
            rename.requires((source->Ok_0, d, force && existed)),
    ensures
        source is Err ==> ret == Err(source->Err_0),
        source is Ok ==> ((ret is Err && destination.ensures((), Err(ret->Err_0))) ||
            (exists|d: D| #[trigger] destination.ensures((), Ok(d)) &&
                rename.ensures((source->Ok_0, d, force && existed), ret))),
))]
#[inline]
pub(crate) fn move_after<S, D, E, T>(
    source: Result<S, E>,
    destination: impl FnOnce() -> Result<D, E>,
    force: bool,
    existed: bool,
    rename: impl FnOnce(S, D, bool) -> Result<T, E>,
) -> Result<T, E> {
    let source = source?;
    let destination = destination()?;
    rename(source, destination, force && existed)
}
