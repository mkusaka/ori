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
