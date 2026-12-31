//! Permission to retire a pack is distinct from selection for copying.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (slot >= local),
))]
#[inline]
pub(super) fn borrowed(slot: usize, local: usize) -> bool {
    slot >= local
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (marked || borrowed),
))]
#[inline]
pub(super) fn protected(marked: bool, borrowed: bool) -> bool {
    marked || borrowed
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret.0 == (rank < cut),
        ret.1 == (ret.0 && delete && !protected),
))]
#[inline]
pub(super) fn geometric(rank: usize, cut: usize, delete: bool, protected: bool) -> (bool, bool) {
    let selected = rank < cut;
    (selected, delete && selected && !protected)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires !same_path ==> verified.requires(()),
    ensures
        same_path ==> !ret,
        !same_path ==> verified.ensures((), ret),
))]
#[inline]
pub(super) fn replacement<F: FnOnce() -> bool>(same_path: bool, verified: F) -> bool {
    !same_path && verified()
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        current ==> index_absent.requires(()),
        current && index_absent.ensures((), Ok(true)) ==> bitmap_absent.requires(()),
    ensures
        !current ==> ret == Ok(false),
        current ==> ((index_absent.ensures((), ret) && ret != Ok(true)) ||
            (index_absent.ensures((), Ok(true)) && bitmap_absent.ensures((), ret))),
))]
#[inline]
pub(super) fn unpublished<E, I, B>(current: bool, index_absent: I, bitmap_absent: B) -> Result<bool, E>
where
    I: FnOnce() -> Result<bool, E>,
    B: FnOnce() -> Result<bool, E>,
{
    Ok(current && index_absent()? && bitmap_absent()?)
}

#[test]
fn copying_a_kept_or_borrowed_pack_does_not_authorize_retirement() {
    // The first borrowed pack sorts ahead of both local packs.
    let mut packs = [(2, false), (3, true), (1, false)];
    for (slot, (_, flag)) in packs.iter_mut().enumerate() {
        *flag = protected(*flag, borrowed(slot, 2));
    }
    packs.sort_by_key(|p| p.0);
    assert_eq!(geometric(0, 3, true, packs[0].1), (true, false));
    assert_eq!(geometric(1, 3, true, packs[1].1), (true, true));
    assert_eq!(geometric(2, 3, true, packs[2].1), (true, false));
    assert_eq!(geometric(1, 1, true, false), (false, false));
    assert_eq!(geometric(1, 3, false, false), (true, false));
}

#[test]
fn rechecks_stop_at_the_first_refusal_or_error() {
    let unexpected = || -> Result<bool, u8> { panic!("unexpected stat") };
    assert!(!replacement(true, || panic!("source used as its own replacement")));
    assert!(!replacement(false, || false));
    assert_eq!(unpublished(false, unexpected, unexpected), Ok(false));
    assert_eq!(unpublished(true, || Ok(false), unexpected), Ok(false));
    assert_eq!(unpublished(true, || Err(1), unexpected), Err(1));
    assert_eq!(unpublished(true, || Ok(true), || Err(2)), Err(2));
    assert_eq!(unpublished(true, || Ok(true), || Ok::<_, u8>(false)), Ok(false));
    assert_eq!(unpublished(true, || Ok(true), || Ok::<_, u8>(true)), Ok(true));
}

/// What to do with a file that the installed multi-pack-index no longer names:
/// `None` abandons the cleanup, `Some(true)` removes it.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        !active ==> current.requires(()),
        !active && current.ensures((), true) ==> marked.requires(()),
    ensures
        active ==> ret == Some(false),
        !active && ret is None ==> current.ensures((), false),
        !active && ret is Some ==> current.ensures((), true) && marked.ensures((), !(ret->Some_0)),
))]
#[inline]
pub(crate) fn sidecar<C: FnOnce() -> bool, M: FnOnce() -> bool>(active: bool, current: C, marked: M) -> Option<bool> {
    if active {
        Some(false)
    } else if current() {
        Some(!marked())
    } else {
        None
    }
}
